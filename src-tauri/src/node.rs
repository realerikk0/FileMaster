//! Headless peer for repeatable integration / network diagnostics.
use anyhow::{Context, Result};
use filemaster::service::Service;
use std::path::PathBuf;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    if args.iter().any(|a| a == "--help") || args.is_empty() {
        println!("FileMaster diagnostic peer\nfilemaster-node --state <directory> [--port 39871] [--name Device] [--download <directory>]\nDevices must be paired before communication; use the desktop pairing window or the service API in diagnostics. Keep state directories separate from the desktop application.");
        return Ok(());
    }
    let root = PathBuf::from(value("--state").context("--state <directory> is required")?);
    let service = Service::new(&root)?;
    let mut settings = service.store.settings()?;
    if let Some(port) = value("--port") {
        settings.listen_port = port.parse()?;
    }
    if let Some(name) = value("--name") {
        settings.device_name = name;
    }
    if let Some(path) = value("--download") {
        settings.download_dir = path;
    }
    settings.public_ip_enabled = false;
    service.save_settings(settings.clone())?;
    service.start()?;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    anyhow::ensure!(
        service.server_error.lock().unwrap().is_none(),
        "{:?}",
        service.server_error.lock().unwrap()
    );
    println!(
        "{}",
        serde_json::json!({"device_id":service.identity.info().device_id,"port":settings.listen_port,"name":settings.device_name})
    );
    tokio::signal::ctrl_c().await?;
    Ok(())
}
