//! `casca-agent [--home <dir>]`: join casca as the model-backed agent named
//! by `$CASCA_AGENT`, on `$CASCA_SOCKET`, with the manifest from the casca
//! home (`--home` or `$CASCA_HOME`). `casca-agent mcp <socket>`: the tool
//! server a model CLI starts (see `relay`).

use std::path::PathBuf;
use std::sync::Arc;

use casca_agent::adapter::ModelAgent;
use casca_agent::backends::{self, Claude, Codex, Script};
use casca_agent::config::Config;
use casca_agent::model::Model;
use casca_plugin::proto::manifest::{AGENT_ENV, SOCKET_ENV};
use casca_plugin::{AgentRunner, Name};

const HOME_ENV: &str = "CASCA_HOME";

async fn serve<M: Model>(model: M, config: Config, socket: PathBuf) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| format!("cannot find this binary: {e}"))?;
    let name = config.name.clone();
    let (agent, unknown) = ModelAgent::new(model, config, me);
    if !unknown.is_empty() {
        return Err(format!(
            "manifest methods {} give no tool: name vendor methods exactly",
            unknown.join(", ")
        ));
    }
    AgentRunner::new(Arc::new(agent))
        .run(&socket, name, env!("CARGO_PKG_VERSION"))
        .await
        .map_err(|e| format!("connection to {}: {e}", socket.display()))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [mode, socket] = args.as_slice()
        && mode == "mcp"
    {
        return Ok(casca_agent::relay::relay(socket.as_ref()).await?);
    }
    let home = match args.as_slice() {
        [flag, home] if flag == "--home" => PathBuf::from(home),
        [] => std::env::var_os(HOME_ENV)
            .map(PathBuf::from)
            .ok_or("give --home or $CASCA_HOME")?,
        _ => return Err("usage: casca-agent [--home <dir>] | casca-agent mcp <socket>".into()),
    };
    let socket = std::env::var_os(SOCKET_ENV)
        .map(PathBuf::from)
        .ok_or("$CASCA_SOCKET is not set")?;
    let name: Name = std::env::var(AGENT_ENV)?.parse()?;
    let user = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let config = Config::load(&home, &user, &name)?;
    let backend = config
        .manifest
        .model
        .as_ref()
        .map(|m| m.backend.to_string())
        .unwrap_or_default();
    let served = match backend.as_str() {
        backends::CLAUDE_CODE => serve(Claude::new(&config.state), config, socket).await,
        backends::CODEX => {
            let codex = Codex::new(PathBuf::from("codex"), config.state.join("codex"));
            serve(codex, config, socket).await
        }
        backends::SCRIPT => serve(Script::smoke(), config, socket).await,
        other => Err(format!("unknown model backend {other:?}")),
    };
    Ok(served?)
}
