//! Native permissions/display probe; optional capture benchmark. Never injects
//! input, reads the clipboard, writes credentials or prompts for OS permission.
#[cfg(feature = "desktop")]
fn main() -> anyhow::Result<()> {
    use std::time::{Duration, Instant};
    let backend = filemaster::remote::native::create();
    let permissions = backend.permissions();
    println!("{}", serde_json::to_string_pretty(&permissions)?);
    let displays = backend.displays()?;
    println!("{}", serde_json::to_string_pretty(&displays)?);
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Ok(());
    }
    anyhow::ensure!(
        args.len() == 2 && args[0] == "--capture",
        "Usage: remote-diagnostics [--capture OUTPUT.jpg]"
    );
    anyhow::ensure!(
        permissions.ready(),
        "Native desktop permissions are unavailable"
    );
    let display = displays
        .iter()
        .find(|d| d.is_primary)
        .or(displays.first())
        .ok_or_else(|| anyhow::anyhow!("No display"))?;
    let first = backend.capture(display)?;
    std::fs::write(&args[1], &first.jpeg)?;
    let started = Instant::now();
    let mut times = Vec::new();
    let mut bytes = 0;
    for _ in 0..60 {
        let begin = Instant::now();
        let frame = backend.capture(display)?;
        bytes += frame.jpeg.len();
        times.push(begin.elapsed().as_secs_f64() * 1000.0);
        std::thread::sleep(Duration::from_millis(67).saturating_sub(begin.elapsed()));
    }
    let elapsed = started.elapsed().as_secs_f64();
    backend.release_all();
    times.sort_by(f64::total_cmp);
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "frames":60,"width":first.width,"height":first.height,"elapsed_seconds":elapsed,
            "capture_encode_p50_ms":times[29],"capture_encode_p95_ms":times[56],
            "fps":60.0/elapsed,"encoded_megabits_per_second":bytes as f64*8.0/elapsed/1_000_000.0,
            "scope":"local native capture and JPEG only; not end-to-end remote latency"
        }))?
    );
    Ok(())
}
#[cfg(not(feature = "desktop"))]
fn main() {
    eprintln!("remote-diagnostics requires the desktop feature");
}
