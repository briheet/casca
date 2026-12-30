//! The Model Context Protocol, as far as tools need it: JSON-RPC 2.0, one
//! object per line. The server answers `initialize`, `tools/list` and
//! `tools/call` from a [`Handler`]; the client is what a scripted backend
//! uses to call tools the way a model CLI would. Must not know what the
//! tools do.

use std::future::Future;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

/// Longest line read in either direction.
pub const MAX_LINE_BYTES: usize = 256 * 1024;
/// The protocol version offered when the client names none.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// What a tool call returned: text for the model, and whether it failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub error: bool,
}

impl Reply {
    pub fn ok(text: impl Into<String>) -> Reply {
        Reply {
            text: text.into(),
            error: false,
        }
    }

    pub fn refused(text: impl Into<String>) -> Reply {
        Reply {
            text: text.into(),
            error: true,
        }
    }
}

/// The tools behind a server.
pub trait Handler: Sync {
    /// `{name, description, inputSchema}` per tool, in a stable order.
    fn list(&self) -> Vec<Value>;
    fn call<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
    ) -> impl Future<Output = Reply> + Send + 'a;
}

/// Read one line of at most [`MAX_LINE_BYTES`]; `None` at the end.
async fn line<R: AsyncRead + Unpin>(reader: &mut BufReader<R>) -> std::io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    let cap = u64::try_from(MAX_LINE_BYTES).unwrap_or(u64::MAX);
    let n = (&mut *reader)
        .take(cap + 1)
        .read_until(b'\n', &mut buf)
        .await?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_LINE_BYTES {
        return Err(std::io::Error::other("line over the cap"));
    }
    Ok(Some(buf))
}

async fn send<W: AsyncWrite + Unpin>(writer: &mut W, message: &Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(message).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

/// Serve one connection until it closes.
pub async fn serve<S, H>(stream: S, handler: &H) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
    H: Handler,
{
    let (read, mut write) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    while let Some(bytes) = line(&mut reader).await? {
        let reply = match serde_json::from_slice::<Value>(&bytes) {
            Ok(message) => answer(handler, message).await,
            Err(_) => Some(json!({"jsonrpc": "2.0", "id": null,
                                  "error": {"code": -32700, "message": "parse error"}})),
        };
        if let Some(reply) = reply {
            send(&mut write, &reply).await?;
        }
    }
    Ok(())
}

/// The response to one message; `None` for a notification.
async fn answer<H: Handler>(handler: &H, message: Value) -> Option<Value> {
    let id = message.get("id").cloned()?;
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match message.get("method").and_then(Value::as_str) {
        Some("initialize") => Ok(json!({
            "protocolVersion": params.get("protocolVersion").cloned()
                .unwrap_or_else(|| PROTOCOL_VERSION.into()),
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "casca", "version": env!("CARGO_PKG_VERSION")},
        })),
        Some("ping") => Ok(json!({})),
        Some("tools/list") => Ok(json!({"tools": handler.list()})),
        Some("tools/call") => match params.get("name").and_then(Value::as_str) {
            Some(name) => {
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let reply = handler.call(name, arguments).await;
                Ok(json!({"content": [{"type": "text", "text": reply.text}],
                          "isError": reply.error}))
            }
            None => Err((-32602, "tools/call needs `name`".to_string())),
        },
        other => Err((-32601, format!("no method {}", other.unwrap_or("(none)")))),
    };
    Some(match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    })
}

/// A tool client over one stream, one request at a time.
#[derive(Debug)]
pub struct Client<S> {
    reader: BufReader<tokio::io::ReadHalf<S>>,
    writer: tokio::io::WriteHalf<S>,
    next: u64,
}

impl<S: AsyncRead + AsyncWrite> Client<S> {
    /// Connect and initialize.
    pub async fn start(stream: S) -> Result<Client<S>, String> {
        let (read, writer) = tokio::io::split(stream);
        let mut client = Client {
            reader: BufReader::new(read),
            writer,
            next: 0,
        };
        client
            .request(
                "initialize",
                json!({"protocolVersion": PROTOCOL_VERSION,
                     "capabilities": {}, "clientInfo": {"name": "casca-script", "version": "0"}}),
            )
            .await?;
        send(
            &mut client.writer,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(client)
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next += 1;
        let message =
            json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params});
        send(&mut self.writer, &message)
            .await
            .map_err(|e| e.to_string())?;
        let bytes = line(&mut self.reader)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("the tool server closed")?;
        let mut reply: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        match reply.get_mut("result") {
            Some(result) => Ok(result.take()),
            None => Err(reply
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("error")
                .to_string()),
        }
    }

    /// Call a tool: its text, and whether it failed.
    pub async fn call(&mut self, name: &str, arguments: Value) -> Result<Reply, String> {
        let result = self
            .request("tools/call", json!({"name": name, "arguments": arguments}))
            .await?;
        Ok(Reply {
            text: result
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            error: result
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo;

    impl Handler for Echo {
        fn list(&self) -> Vec<Value> {
            vec![json!({"name": "echo"})]
        }

        async fn call(&self, name: &str, arguments: Value) -> Reply {
            if name == "echo" {
                Reply::ok(arguments.to_string())
            } else {
                Reply::refused("no")
            }
        }
    }

    #[tokio::test]
    async fn a_client_lists_and_calls_tools() {
        let (a, b) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move { serve(b, &Echo).await });
        let mut client = Client::start(a).await.unwrap();
        let tools = client.request("tools/list", json!({})).await.unwrap();
        assert_eq!(tools["tools"][0]["name"], "echo");
        assert_eq!(
            client.call("echo", json!({"x": 1})).await.unwrap(),
            Reply::ok(r#"{"x":1}"#)
        );
        assert!(client.call("other", json!({})).await.unwrap().error);
        assert!(
            client
                .request("nope", json!({}))
                .await
                .unwrap_err()
                .contains("no method")
        );
        drop(client);
        server.await.unwrap().unwrap();
    }
}
