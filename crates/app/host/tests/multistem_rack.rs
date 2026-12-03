//! End-to-end RackAudio multi-stem AudioGraph output routing and live
//! `Rack::set_param(Scope, ParamAddr)` tests.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing
)]

use std::path::Path;

use contra_host::rack::{Event, HostNote, Mix, Rack, Store, StoreConfig, ir};

const RATE: u32 = 48_000;

fn note_on(key: u8) -> (u32, Event) {
    (
        0,
        Event::NoteOn {
            note: HostNote {
                port: 0,
                channel: 0,
                key,
                id: -1,
                clap: true,
            },
            velocity: 1.0,
            tune: 0.0,
        },
    )
}
