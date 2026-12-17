//! Finds plugins and runs sound through them, to check the hosting code:
//!
//! ```sh
//! cargo run --release -p transmogrify-plugins --example plugin-check          # list
//! cargo run --release -p transmogrify-plugins --example plugin-check -- zam   # try matches
//! ```

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use transmogrify_plugins::{scan, Event, RemotePlugin};

fn main() {
    transmogrify_plugins::run_if_requested();
    let wanted = std::env::args().nth(1).map(|w| w.to_lowercase());
    let started = Instant::now();
    let plugins = scan(|_| {});
    println!("{} plugins in {:.1?}", plugins.len(), started.elapsed());
    let step: usize = std::env::args()
        .nth(2)
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    let (mut good, mut bad, mut matched) = (0, 0, 0);
    for plugin in &plugins {
        let label = format!(
            "{:5} {} ({})",
            plugin.format.label(),
            plugin.name,
            plugin.vendor
        );
        let Some(wanted) = &wanted else {
            println!("{label}");
            continue;
        };
        if !label.to_lowercase().contains(wanted) {
            continue;
        }
        matched += 1;
        if matched % step != 0 {
            continue;
        }
        match check(plugin) {
            Ok(report) => {
                good += 1;
                println!("ok    {label}: {report}");
            }
            Err(err) => {
                bad += 1;
                println!("FAIL  {label}: {err:#}");
            }
        }
    }
    if wanted.is_some() {
        println!("{good} work, {bad} do not");
    }
}

fn check(plugin: &transmogrify_plugins::PluginRef) -> anyhow::Result<String> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let load = |state| {
        let events = events.clone();
        RemotePlugin::load(plugin, state, move |event| {
            events.lock().unwrap().push(event)
        })
    };
    let started = Instant::now();
    let mut remote = load(None)?;
    let loaded = started.elapsed();
    let tone = |at: usize| (at as f32 * 0.06).sin() * 0.25;
    let run = |remote: &mut RemotePlugin| -> anyhow::Result<(f32, Duration)> {
        let mut sum = 0.0;
        let started = Instant::now();
        for block in 0..100 {
            let mut samples: Vec<f32> = (0..960).map(|i| tone(block * 960 + i)).collect();
            remote.process(&mut samples)?;
            if block >= 50 {
                sum += samples.iter().map(|s| s * s).sum::<f32>();
            }
        }
        Ok(((sum / 48_000.0).sqrt(), started.elapsed() / 100))
    };
    let (before, time) = run(&mut remote)?;
    // Move the first setting and see that it is kept.
    let mut kept = "no settings".to_string();
    if let Some(param) = remote.info().params.first().cloned() {
        let target = if (param.value - param.max).abs() > 1e-6 {
            param.max
        } else {
            param.min
        };
        remote.control().set_param(param.id, target);
        // Settings are saved once sound has passed and they have settled.
        run(&mut remote)?;
        std::thread::sleep(Duration::from_millis(800));
        let state = events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| match event {
                Event::State(state) => Some(state.clone()),
                Event::Changed(_) => None,
            });
        drop(remote);
        let again = load(state)?;
        let now = again
            .info()
            .params
            .iter()
            .find(|p| p.id == param.id)
            .map_or(f64::NAN, |p| p.value);
        anyhow::ensure!(
            (now - target).abs() <= (param.max - param.min).abs() * 0.01 + 1e-6,
            "setting “{}” came back as {now}, not {target}",
            param.name
        );
        kept = format!("“{}” kept ({})", param.name, again.info().params[0].text);
        return Ok(format!(
            "loaded in {loaded:.0?}, level {before:.3} (in 0.177), {time:.0?} per 20 ms, {} settings, window {}, {kept}",
            again.info().params.len(),
            again.info().has_editor
        ));
    }
    Ok(format!(
        "loaded in {loaded:.0?}, level {before:.3}, {time:.0?} per 20 ms, {kept}"
    ))
}
