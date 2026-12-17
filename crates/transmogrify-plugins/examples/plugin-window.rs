//! Opens a plugin's window for a few seconds while sound runs through it:
//! `cargo run --release -p transmogrify-plugins --example plugin-window -- vst3 zamcomp`

use std::time::{Duration, Instant};

use transmogrify_plugins::{scan, RemotePlugin};

fn main() -> anyhow::Result<()> {
    transmogrify_plugins::run_if_requested();
    let mut args = std::env::args().skip(1).map(|arg| arg.to_lowercase());
    let (format, name) = (
        args.next().unwrap_or_default(),
        args.next().unwrap_or_default(),
    );
    let plugin = scan(|_| {})
        .into_iter()
        .find(|p| {
            p.format.label().to_lowercase() == format && p.name.to_lowercase().contains(&name)
        })
        .ok_or_else(|| anyhow::anyhow!("no such plugin"))?;
    println!("{plugin:?}");
    let mut remote = RemotePlugin::load(&plugin, None, |event| {
        let text = format!("{event:?}");
        println!("{}", text.chars().take(160).collect::<String>());
    })?;
    println!("loaded, window: {}", remote.info().has_editor);
    remote.control().open_editor();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(6) {
        remote.process(&mut [0.1; 960])?;
        std::thread::sleep(Duration::from_millis(18));
    }
    remote.control().close_editor();
    remote.process(&mut [0.1; 960])?;
    println!("closed cleanly");
    Ok(())
}
