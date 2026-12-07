use anyhow::{bail, Context, Result};
use filemaster::mcp::{ipc::read_config, Adapter};

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let first = args
        .next()
        .context("Usage: filemaster-mcp --config <desktop-granted-client.json> | --print-tools")?;
    if first == "--print-tools" {
        if args.next().is_some() {
            bail!("Unexpected arguments")
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&filemaster::mcp::schema::tools())?
        );
        return Ok(());
    }
    if first != "--config" {
        bail!("Usage: filemaster-mcp --config <desktop-granted-client.json>")
    }
    let path = args.next().context("Missing client configuration path")?;
    if args.next().is_some() {
        bail!("Unexpected arguments")
    }
    let config = read_config(std::path::Path::new(&path))
        .context("Cannot read the explicit desktop client grant")?;
    // All protocol output belongs to rmcp. Errors are returned on stderr only.
    Adapter::new(config).run_stdio().await
}
