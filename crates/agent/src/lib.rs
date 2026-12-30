//! A model-backed casca agent: the kit's `Agent` driven by a coding-agent
//! CLI (`backends`) through the `Model` seam (`model`), with casca itself
//! as the model's only tools (`tools`, `bridge`, `mcp`).

pub mod adapter;
pub mod backends;
pub mod bridge;
pub mod config;
pub mod mcp;
pub mod model;
pub mod prompt;
pub mod relay;
pub mod tools;
