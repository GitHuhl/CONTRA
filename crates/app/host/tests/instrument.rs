//! Real instruments end to end: file → IR → plan → engine → sound.
#![cfg(test)]

use std::path::Path;
use std::sync::Arc;

use contra_engine::{Engine, Event, HostNote, HostPattern, SampleTime, Timed};
use contra_stream::{Store, StoreConfig};

const RATE: u32 = 48_000;
const AREIA: &str = "/data/main/Libraries/Kontakt/Areia 1.2.0 [Audio Imperia]/Instruments/01 Core Technique Patches/01 Areia - 16 Violins - Core Techniques.nki";

fn note(key: u8, on: bool) -> Timed<Event> {
    let body = if on {
        Event::NoteOn {
            note: HostNote {
                port: 0,
                channel: 0,
                key,
                id: -1,
                clap: true,
            },
            velocity: 0.8,
            tune: 0.0,
        }
    } else {
        Event::NoteOff(HostPattern {
            port: 0,
            channel: 0,
            key: i32::from(key),
            id: -1,
            clap: true,
        })
    };
    Timed {
        at: SampleTime(0),
        body,
    }
}

#[test]
fn areia_violins_sound_on_the_fresh_engine() {
    let path = Path::new(AREIA);
    if !path.exists() {
        return;
    }
    let t = std::time::Instant::now();
    let mut store = Store::new(StoreConfig::DEFAULT).unwrap();
    let loaded = contra_host::instrument::load(path, RATE, &mut store).unwrap();
    let load = t.elapsed();
    eprintln!(
        "{}: {} active zones, {} saved zones in ZoneTable ({} bytes = {:.2} MiB, {} loops, {} custom names, {} user zones), {} scripts, loaded in {load:?}",
        loaded.name,
        loaded.plan.zones.len(),
        loaded.plan.zone_table.len(),
        loaded.plan.zone_table.heap_bytes(),
        loaded.plan.zone_table.heap_bytes() as f64 / (1024.0 * 1024.0),
        loaded.plan.zone_table.loops.len(),
        loaded.plan.zone_table.custom_names.len(),
        loaded.plan.user_zones.len(),
        loaded.plan.scripts.len(),
    );
    assert!(
        loaded.plan.user_zones.is_empty(),
        "saved-only instrument allocates 0 user zones"
    );
    assert!(
        loaded.plan.zone_table.heap_bytes() < 4_000_000,
        "Areia ZoneTable metadata exceeded 4 MB: {} bytes",
        loaded.plan.zone_table.heap_bytes()
    );
    for d in &loaded.diagnostics {
        eprintln!("  {:?} {}: {}", d.impact, d.feature, d.detail);
    }
    let mut e = Engine::new(Arc::new(loaded.plan), store.client(), RATE);
    let mut peak = 0f32;
    let mut out = vec![[0.0; 2]; 512];
    e.process(&mut out, &[note(60, true)]);
    for _ in 0..(RATE as usize / 512) {
        e.process(&mut out, &[]);
        peak = out
            .iter()
            .fold(peak, |p, f| p.max(f[0].abs()).max(f[1].abs()));
    }
    e.process(&mut out, &[note(60, false)]);
    eprintln!(
        "peak {peak}, stats {:?}, faults {:?}",
        e.stats(),
        e.script_faults()
    );
    assert!(peak > 1e-3, "a held C4 sounds");
}
