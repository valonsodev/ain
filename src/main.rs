mod app;
mod config;
mod filter;
mod gpu;
mod stroke;

use anyhow::Context;

fn main() -> anyhow::Result<()> {
    let config = config::parse_args();
    app::run(config).context("ain failed")
}
