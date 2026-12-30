//! A plugin for an app that exists only in memory: one window with one
//! terminal. Text sent to the terminal is "run" at once and listed as a
//! command block. Usage: `demo <socket path>`. The worked example of
//! docs/plugins.md, and what the smoke test drives.

use std::sync::{Arc, Mutex};

use casca_plugin::proto::methods::terminal::{self, Command, CommandsResult};
use casca_plugin::{Answer, Interface, Name, Node, Plugin, Runner, Terminal};

#[derive(Default)]
struct Demo {
    commands: Mutex<Vec<Command>>,
}

impl Plugin for Demo {
    fn tree(&self) -> Vec<Node> {
        let terminal = Node::new("t1".into(), "terminal".into(), "demo shell")
            .with(Interface::of::<terminal::V1>().without(&["open", "search"]))
            .mount("tty:demo1");
        vec![Node::new("w1".into(), "window".into(), "Demo").child(terminal)]
    }

    fn terminal(&self) -> Option<&dyn Terminal> {
        Some(self)
    }
}

impl Terminal for Demo {
    fn send_text<'a>(&'a self, _node: &'a Name, text: &'a str) -> Answer<'a, ()> {
        Box::pin(async move {
            let mut commands = self.commands.lock().expect("demo lock poisoned");
            let id = commands.len() as u64 + 1;
            commands.push(Command {
                id,
                command: text.trim_end().into(),
                directory: "/demo".into(),
                exit_code: Some(0),
                duration_ms: Some(1),
                output_bytes: 0,
            });
            Ok(())
        })
    }

    fn commands<'a>(&'a self, _node: &'a Name, limit: usize) -> Answer<'a, CommandsResult> {
        Box::pin(async move {
            let commands = self.commands.lock().expect("demo lock poisoned");
            let newest: Vec<Command> = commands.iter().rev().take(limit).cloned().collect();
            Ok(CommandsResult {
                more: commands.len() > limit,
                commands: newest,
            })
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), casca_client::Error> {
    let socket = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "casca.sock".into());
    Runner::new(Arc::new(Demo::default()))
        .run(socket.as_ref(), "demo".into(), "1")
        .await
}
