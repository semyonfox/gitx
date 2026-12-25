//! Times the engines on packages made up here, so nobody's code is ever run
//! just to find out which one is fastest.

use std::{collections::BTreeMap, fs, path::PathBuf, time::Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha512};

use super::{lock::Lock, prepare};
use crate::{
    contract,
    display::{Style, colorize},
    error::{NodgetError, Result},
    report,
    tool::{
        engine::Engine,
        home::{self, Home},
    },
    toolchain,
};

const PACKAGES: usize = 60;
const FILES: usize = 25;
const ROUNDS: usize = 3;
/// Another engine has to be clearly faster than npm to take its place.
const SHARE_SAVED: f64 = 0.2;
const MS_SAVED: f64 = 100.0;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Timings {
    engines: BTreeMap<String, Timed>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Timed {
    /// which build of the engine this was, so an update asks for a new timing
    build: String,
    ms: f64,
}

fn build_of(engine: Engine) -> Option<String> {
    let path = toolchain::find_on_path(engine.as_str())?
        .canonicalize()
        .ok()?;
    let changed = path.metadata().ok()?.modified().ok()?;
    let seconds = changed
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format!("{} {seconds}", path.display()))
}

fn file(home: &Home) -> PathBuf {
    home.root().join("engines.json")
}

/// The engine to use here, or nothing when npm is as good. The first time, and
/// after an engine was updated, a quick round in the background finds out and
/// this run takes the likely winner. Any engine gives the same files.
pub fn choice(home: &Home, engines: &[Engine]) -> Option<Engine> {
    if let Some(timings) = current(home, engines) {
        return fastest(&timings);
    }
    // a build server starts from nothing every time, so it would never pay off
    if std::env::var_os("CI").is_none() {
        let _ = toolchain::in_background(&["refresh-engines"]);
    }
    engines.contains(&Engine::Bun).then_some(Engine::Bun)
}

fn current(home: &Home, engines: &[Engine]) -> Option<Timings> {
    let saved: Option<Timings> = home::read_json(&file(home), "engine timings").ok()?;
    saved.filter(|timings| {
        engines.iter().all(|engine| {
            let timed = timings.engines.get(engine.as_str());
            timed.is_some_and(|timed| Some(&timed.build) == build_of(*engine).as_ref())
        })
    })
}

/// The background half of [`choice`]. Several tools may have asked at once.
pub fn refresh() -> Result<()> {
    let home = Home::open()?;
    let _lock = home.lock("engine timing")?;
    let engines: Vec<_> = Engine::ALL
        .into_iter()
        .filter(|engine| build_of(*engine).is_some())
        .collect();
    if current(&home, &engines).is_none() {
        time(&home, 1)?;
    }
    Ok(())
}

fn fastest(timings: &Timings) -> Option<Engine> {
    let ms = |engine: Engine| timings.engines.get(engine.as_str()).map(|timed| timed.ms);
    let npm = ms(Engine::Npm)?;
    Engine::ALL
        .into_iter()
        .filter_map(|engine| Some((engine, ms(engine)?)))
        .filter(|(_, ms)| *ms <= npm * (1.0 - SHARE_SAVED) && npm - ms >= MS_SAVED)
        .min_by(|left, right| left.1.total_cmp(&right.1))
        .map(|(engine, _)| engine)
}

fn time(home: &Home, rounds: usize) -> Result<(Timings, BTreeMap<&'static str, String>)> {
    let room = tempfile::Builder::new()
        .prefix("timing-")
        .tempdir_in(home.root())
        .map_err(home::io(home.root(), "making room in"))?;
    let (package, lock, packages) = made_up(room.path())?;
    let mut timings = Timings::default();
    let mut failed = BTreeMap::new();
    for engine in Engine::ALL {
        let Some(build) = build_of(engine) else {
            continue;
        };
        report::detail(format!("timing {}", engine.as_str()));
        // one that fails counts as slowest, so it is not tried again each time
        let mut ms: f64 = 1e6;
        for round in 0..rounds {
            let folder = room.path().join(format!("{}-{round}", engine.as_str()));
            fs::create_dir(&folder).map_err(home::io(&folder, "creating"))?;
            let start = Instant::now();
            match prepare::install(engine, &lock, &package, &packages, false, &folder) {
                Ok(()) => ms = ms.min((start.elapsed().as_secs_f64() * 1000.0).round()),
                Err(error) => {
                    failed.insert(engine.as_str(), crate::render_error(&error));
                    break;
                }
            }
        }
        timings
            .engines
            .insert(engine.as_str().to_string(), Timed { build, ms });
    }
    home::write_json(&file(home), &timings)?;
    Ok((timings, failed))
}

pub fn measure() -> Result<String> {
    let (timings, failed) = time(&Home::open()?, ROUNDS)?;
    let chosen = fastest(&timings);
    let used = chosen.unwrap_or(Engine::Npm).as_str();
    let times: BTreeMap<_, _> = timings
        .engines
        .iter()
        .filter(|(name, _)| !failed.contains_key(name.as_str()))
        .map(|(name, timed)| (name, timed.ms))
        .collect();
    contract::answer(
        &json!({"schema": "nodget.engines/1", "ms": times, "failed": failed, "used": used}),
        || {
            let mut lines = vec![format!("{PACKAGES} made-up packages, best of {ROUNDS}")];
            for (name, ms) in &times {
                let style = if *name == used {
                    Style::Accent
                } else {
                    Style::Muted
                };
                lines.push(format!(
                    "  {} {ms:>6.0} ms",
                    colorize(style, format!("{name:<5}"))
                ));
            }
            for (name, why) in &failed {
                lines.push(format!("  {name:<5} did not work: {why}"));
            }
            lines.push(match chosen {
                Some(engine) => format!(
                    "npm tools are now prepared with {}. All of them give the same files",
                    engine.as_str()
                ),
                None => "npm stays, because nothing here is clearly faster".to_string(),
            });
            lines.join("\n")
        },
    )
}

type MadeUp = (String, Lock, Vec<(super::lock::Entry, PathBuf)>);

fn made_up(room: &std::path::Path) -> Result<MadeUp> {
    let mut wanted = serde_json::Map::new();
    let mut places = serde_json::Map::new();
    let mut files = BTreeMap::new();
    for number in 0..PACKAGES {
        let name = format!("nodget-timing-{number}");
        let manifest = json!({"name": name, "version": "1.0.0"}).to_string();
        let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut add = |path: String, body: &[u8]| {
            let mut header = tar::Header::new_ustar();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            archive.append_data(&mut header, path, body)
        };
        let written = add("package/package.json".to_string(), manifest.as_bytes()).and_then(|()| {
            (0..FILES).try_for_each(|part| {
                let body = format!("exports.part{part} = {number};\n").repeat(40 + 10 * part);
                add(format!("package/lib/part{part}.js"), body.as_bytes())
            })
        });
        let bytes = written
            .and_then(|()| archive.into_inner())
            .and_then(flate2::write::GzEncoder::finish)
            .map_err(home::io(room, "making test packages in"))?;
        let integrity = format!("sha512-{}", STANDARD.encode(Sha512::digest(&bytes)));
        let path = room.join(format!("{name}.tgz"));
        fs::write(&path, bytes).map_err(home::io(&path, "writing"))?;
        files.insert(name.clone(), path);
        places.insert(
            format!("node_modules/{name}"),
            json!({"version": "1.0.0", "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz"), "integrity": integrity}),
        );
        wanted.insert(name, json!("1.0.0"));
    }
    let package =
        json!({"name": "nodget-tool", "version": "0.0.0", "private": true, "dependencies": wanted});
    places.insert(
        String::new(),
        json!({"name": "nodget-tool", "version": "0.0.0", "dependencies": wanted}),
    );
    let lock = Lock::parse(
        &json!({"name": "nodget-tool", "version": "0.0.0", "lockfileVersion": 3, "requires": true, "packages": places}).to_string(),
    )?;
    let packages =
        lock.for_this_computer()?
            .into_iter()
            .map(|entry| {
                let path = files.get(&entry.name).cloned().ok_or_else(|| {
                    NodgetError::Message(format!("no test package {}", entry.name))
                })?;
                Ok((entry, path))
            })
            .collect::<Result<_>>()?;
    Ok((package.to_string(), lock, packages))
}
