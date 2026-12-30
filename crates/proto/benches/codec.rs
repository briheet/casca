//! Benchmarks for the protocol codec (PERF-H1). The fixture is a trace of the
//! message shapes the daemon exchanges with an adapter, an agent and the CLI.
#![expect(missing_docs, clippy::unwrap_used, reason = "benchmark harness")]

use std::hint::black_box;
use std::sync::Arc;

use casca_proto::{Event, Message};
use criterion::{Criterion, criterion_group, criterion_main};

const TRACE: &str = include_str!("fixtures/trace.jsonl");
const SUBSCRIBERS: usize = 8;

fn codec(c: &mut Criterion) {
    let messages: Vec<Message> = TRACE
        .lines()
        .map(|l| Message::parse(l.as_bytes()).unwrap())
        .collect();
    let event: Event = messages
        .iter()
        .find_map(|m| match m {
            Message::Notification {
                params: Some(p), ..
            } => serde_json::from_value(p.clone()).ok(),
            _ => None,
        })
        .unwrap();

    c.bench_function("decode/trace", |b| {
        b.iter(|| {
            for line in TRACE.lines() {
                black_box(Message::parse(black_box(line.as_bytes())).unwrap());
            }
        });
    });
    c.bench_function("encode/trace", |b| {
        let mut out = Vec::new();
        b.iter(|| {
            for message in &messages {
                out.clear();
                message.encode(&mut out);
                black_box(&out);
            }
        });
    });
    // One event delivered to SUBSCRIBERS connections, as the event service
    // does: encoded once, then shared.
    c.bench_function("event_fanout/8", |b| {
        b.iter(|| {
            let mut line = Vec::new();
            Message::encode_notification("event", black_box(&event), &mut line);
            let line = Arc::<[u8]>::from(line);
            for _ in 0..SUBSCRIBERS {
                black_box(line.clone());
            }
        });
    });
}

criterion_group!(benches, codec);
criterion_main!(benches);
