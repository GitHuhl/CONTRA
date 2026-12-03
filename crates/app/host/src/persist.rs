//! A part's script state for the project: persistent KSP variables,
//! captured incrementally on the audio thread via [`Capture`] and serialized to saved form.

use std::collections::HashMap;

use contra_engine::{Engine, Text};
use contra_ksp::{Cells, FIRST_UI_ID, Persistence, Script};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vars {
    pub script: usize,
    pub vars: Vec<Var>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Var {
    pub name: Box<str>,
    pub real: bool,
    pub text: bool,
    pub base: u32,
    pub len: u32,
    pub control: Option<i32>,
    pub instrument: bool,
}

impl Vars {
    #[must_use]
    pub fn of(script: usize, compiled: &Script) -> Self {
        let control = |n: usize| {
            let n = u32::try_from(n).ok()?;
            compiled.controls.iter().find(|c| c.variable == n)?;
            Some(FIRST_UI_ID + i32::try_from(n).ok()?)
        };
        let vars = compiled
            .variables
            .iter()
            .enumerate()
            .filter(|(_, v)| v.persistence != Persistence::None)
            .filter_map(|(n, v)| {
                let (real, text, base, len) = match v.cells {
                    Cells::Int { base, len } => (false, false, base, len),
                    Cells::Real { base, len } => (true, false, base, len),
                    Cells::Text { base, len } => (false, true, base, len),
                    _ => return None,
                };
                Some(Var {
                    name: v.name.clone(),
                    real,
                    text,
                    base,
                    len,
                    control: control(n),
                    instrument: v.persistence == Persistence::Instrument,
                })
            })
            .collect();
        Self {
            script,
            vars,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn recall(&self, saved: &[String]) -> contra_engine::Saved {
        let restore = contra_ksp::restore(saved, |key| {
            let var = self.vars.iter().find(|v| contra_ksp::named(&v.name, key))?;
            let (base, len) = (var.base, var.len);
            Some(match (var.text, var.real) {
                (true, _) => Cells::Text { base, len },
                (false, true) => Cells::Real { base, len },
                (false, false) => Cells::Int { base, len },
            })
        });
        contra_engine::Saved {
            ints: restore.ints,
            texts: restore
                .texts
                .iter()
                .map(|(c, t)| (*c, Text::from_str_cut(t).0))
                .collect(),
        }
    }
}

pub struct Capture {
    pub(crate) part: usize,
    pub(crate) generation: u64,
    pub(crate) persist_epoch: u64,
    spans: Box<[Span]>,
    values: Box<[i64]>,
    controls: Box<[(u8, usize, usize)]>,
    text_spans: Box<[Span]>,
    texts: Box<[Text]>,
    seen: Box<[Option<u32>]>,
    fresh: Box<[bool]>,
    at: Cursor,
}

#[derive(Clone, Copy, Debug)]
struct Span {
    slot: u8,
    base: usize,
    len: usize,
    to: usize,
    read: bool,
    control: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Cursor {
    #[default]
    Start,
    Numbers(usize, usize),
    Texts(usize, usize),
    Controls(usize),
    Done,
}

const TEXT_WEIGHT: usize = size_of::<Text>() / size_of::<i64>();
const CONTROL_WEIGHT: usize = 16;

fn is_fresh(fresh: &[bool], slot: u8) -> bool {
    fresh.get(usize::from(slot)).copied().unwrap_or(false)
}

fn keep_spans<T: Copy>(
    mine: &mut [Span],
    theirs: &[Span],
    dst: &mut [T],
    src: &[T],
    fresh: &[bool],
) {
    for (m, t) in mine
        .iter_mut()
        .zip(theirs)
        .filter(|(s, _)| !is_fresh(fresh, s.slot))
    {
        m.read = t.read;
        let range = m.to..m.to + m.len;
        if let (Some(to), Some(from)) = (dst.get_mut(range.clone()), src.get(range)) {
            to.copy_from_slice(from);
        }
    }
}

fn upsert_entry(
    entries: &mut Vec<String>,
    by_name: &mut HashMap<String, usize>,
    key: String,
    entry: String,
) {
    match by_name.get(&key).and_then(|&n| entries.get_mut(n)) {
        Some(old) => *old = entry,
        None => {
            by_name.insert(key, entries.len());
            entries.push(entry);
        }
    }
}

impl Capture {
    #[must_use]
    pub fn new(part: usize, generation: u64, slots: &[Vars]) -> Box<Self> {
        let slotted = || {
            slots
                .iter()
                .enumerate()
                .filter_map(|(s, v)| Some((u8::try_from(s).ok()?, v)))
        };
        let build_spans = |text: bool| -> Box<[Span]> {
            let mut to = 0;
            slotted()
                .flat_map(|(slot, v)| v.vars.iter().map(move |var| (slot, var)))
                .filter(|(_, var)| var.text == text)
                .filter_map(|(slot, var)| {
                    let (base, len) = (
                        usize::try_from(var.base).ok()?,
                        usize::try_from(var.len).ok()?,
                    );
                    let span = Span {
                        slot,
                        base,
                        len,
                        to,
                        read: false,
                        control: var.control.is_some(),
                    };
                    to += len;
                    Some(span)
                })
                .collect()
        };
        let (spans, text_spans) = (build_spans(false), build_spans(true));
        let controls = spans
            .iter()
            .filter(|s| s.control)
            .flat_map(|s| (0..s.len).map(move |n| (s.slot, s.base + n, s.to + n)))
            .collect();
        Box::new(Self {
            part,
            generation,
            persist_epoch: 0,
            values: vec![0; spans.iter().map(|s| s.len).sum()].into(),
            texts: vec![Text::EMPTY; text_spans.iter().map(|s| s.len).sum()].into(),
            spans,
            controls,
            text_spans,
            seen: vec![None; slots.len()].into(),
            fresh: vec![false; slots.len()].into(),
            at: Cursor::Start,
        })
    }

    pub(crate) fn read(&mut self, engine: &mut Engine, budget: &mut usize) -> bool {
        if self.at == Cursor::Start {
            self.begin(engine);
            self.at = Cursor::Numbers(0, 0);
        }
        let engine = &*engine;
        if let Cursor::Numbers(span, done) = self.at {
            let mut at = (span, done);
            if !copy(
                &mut self.spans,
                &mut self.values,
                &self.fresh,
                &mut at,
                budget,
                1,
                |s, r| engine.vm(s)?.cells(r),
            ) {
                self.at = Cursor::Numbers(at.0, at.1);
                return false;
            }
            self.at = Cursor::Texts(0, 0);
        }
        if let Cursor::Texts(span, done) = self.at {
            let mut at = (span, done);
            if !copy(
                &mut self.text_spans,
                &mut self.texts,
                &self.fresh,
                &mut at,
                budget,
                TEXT_WEIGHT,
                |s, r| engine.vm(s)?.texts(r),
            ) {
                self.at = Cursor::Texts(at.0, at.1);
                return false;
            }
            self.at = Cursor::Controls(0);
        }
        if let Cursor::Controls(mut next) = self.at {
            while let Some(&(slot, cell, to)) = self.controls.get(next) {
                let fresh = is_fresh(&self.fresh, slot);
                let Some(left) = budget.checked_sub(if fresh { CONTROL_WEIGHT } else { 1 }) else {
                    self.at = Cursor::Controls(next);
                    return false;
                };
                *budget = left;
                if fresh
                    && let (Some(saved), Some(value)) =
                        (engine.script_saved_in(slot, cell), self.values.get_mut(to))
                {
                    *value = saved;
                }
                next += 1;
            }
            self.at = Cursor::Done;
        }
        true
    }

    fn begin(&mut self, engine: &mut Engine) {
        for (slot, (seen, fresh)) in (0u8..).zip(self.seen.iter_mut().zip(self.fresh.iter_mut())) {
            let now = engine.vm(slot).map(contra_engine::Vm::runs);
            *fresh = now.is_none() || *seen != now;
            *seen = now;
        }
    }

    pub(crate) fn is_at_start(&self) -> bool {
        self.at == Cursor::Start
    }

    pub fn after(&mut self, last: Option<&Self>) {
        match last.filter(|l| l.seen.len() == self.seen.len()) {
            Some(last) => self.seen.copy_from_slice(&last.seen),
            None => self.seen.fill(None),
        }
        self.persist_epoch = 0;
        self.fresh.fill(false);
        self.at = Cursor::Start;
    }

    fn keep(&mut self, last: Option<&mut Self>) {
        let Some(last) = last.filter(|l| l.generation == self.generation) else {
            return;
        };
        keep_spans(
            &mut self.spans,
            &last.spans,
            &mut self.values,
            &last.values,
            &self.fresh,
        );
        keep_spans(
            &mut self.text_spans,
            &last.text_spans,
            &mut self.texts,
            &last.texts,
            &self.fresh,
        );
    }
}

pub(crate) fn landed(
    mut c: Box<Capture>,
    latest: &mut Option<Box<Capture>>,
    spare: &mut Option<Box<Capture>>,
) {
    if c.at == Cursor::Done && (c.fresh.contains(&true) || latest.is_none()) {
        c.keep(latest.as_deref_mut());
        *spare = latest.replace(c);
    } else {
        *spare = Some(c);
    }
}

fn copy<'e, T: Copy + 'e>(
    spans: &mut [Span],
    values: &mut [T],
    fresh: &[bool],
    at: &mut (usize, usize),
    budget: &mut usize,
    weight: usize,
    cells: impl Fn(u8, std::ops::Range<usize>) -> Option<&'e [T]>,
) -> bool {
    while let Some(span) = spans.get_mut(at.0) {
        let left = span.len.saturating_sub(at.1);
        if left == 0 || !is_fresh(fresh, span.slot) {
            *at = (at.0 + 1, 0);
            continue;
        }
        let n = left.min(*budget / weight);
        if n == 0 {
            return false;
        }
        *budget -= n * weight;
        if at.1 == 0 {
            span.read = true;
        }
        let (from, to) = (span.base + at.1, span.to + at.1);
        match (cells(span.slot, from..from + n), values.get_mut(to..to + n)) {
            (Some(src), Some(dst)) => dst.copy_from_slice(src),
            _ => span.read = false,
        }
        at.1 += n;
    }
    true
}

#[must_use]
pub fn saved(loaded: &[Vec<String>], slots: &[Vars], capture: &Capture) -> Vec<Vec<String>> {
    let spans: HashMap<(u8, usize, bool), Span> = capture
        .spans
        .iter()
        .map(|s| ((s.slot, s.base, false), *s))
        .chain(
            capture
                .text_spans
                .iter()
                .map(|s| ((s.slot, s.base, true), *s)),
        )
        .collect();
    let mut out = loaded.to_vec();
    for (slot, vars) in slots.iter().enumerate() {
        let (Ok(slot), Some(entries)) = (u8::try_from(slot), out.get_mut(vars.script)) else {
            continue;
        };
        let mut by_name: HashMap<String, usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(n, e)| Some((bare(e.split(' ').next()?), n)))
            .collect();
        for var in &vars.vars {
            let Some(span) = usize::try_from(var.base)
                .ok()
                .and_then(|base| spans.get(&(slot, base, var.text)))
                .filter(|s| s.read && usize::try_from(var.len).is_ok_and(|len| len == s.len))
            else {
                continue;
            };
            let range = span.to..span.to + span.len;
            let entry = if var.text {
                let Some(values) = capture.texts.get(range) else {
                    continue;
                };
                let values: Vec<&str> = values.iter().map(Text::as_str).collect();
                let end = if values.len() > 1 { "\n" } else { "" };
                format!("{} {}{end}", var.name, values.join("\n"))
            } else {
                let Some(values) = capture.values.get(range) else {
                    continue;
                };
                numbers_entry(&var.name, values, var.real)
            };
            upsert_entry(entries, &mut by_name, bare(&var.name), entry);
        }
    }
    out
}

fn numbers_entry(name: &str, cells: &[i64], real: bool) -> String {
    use std::fmt::Write as _;
    let mut entry = String::with_capacity(name.len() + cells.len() * 4);
    entry.push_str(name);
    for &cell in cells {
        let _ = if real {
            write!(entry, " {}", f64::from_bits(cell.cast_unsigned()))
        } else {
            write!(entry, " {}", cell as i32)
        };
    }
    entry
}

fn bare(name: &str) -> String {
    name.trim_start_matches(['$', '%', '~', '?', '@', '!'])
        .to_ascii_lowercase()
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_values_replace_the_loaded_ones_in_kontakts_form() {
        let script = contra_ksp::compile(
            "on init
                declare ui_knob $vol(0, 100, 1)
                declare ~tone
                declare %steps[3]
                declare $scratch
                declare @name
                make_persistent($vol)
                make_persistent(~tone)
                make_persistent(%steps)
                make_persistent(@name)
            end on",
            &[],
        )
        .unwrap();
        let vars = Vars::of(0, &script);
        let names: Vec<_> = vars.vars.iter().map(|v| &*v.name).collect();
        assert_eq!(names, ["$vol", "~tone", "%steps", "@name"]);
        assert!(vars.vars[0].control.is_some() && vars.vars[1].control.is_none());
        let mut capture = Capture::new(0, 0, std::slice::from_ref(&vars));
        let cell = |name: &str| vars.vars.iter().find(|v| &*v.name == name).unwrap().base;
        capture.spans.iter_mut().for_each(|s| s.read = true);
        capture.text_spans.iter_mut().for_each(|s| s.read = true);
        let set = |c: &mut Capture, cell: u32, v: i64| {
            let span = c
                .spans
                .iter()
                .find(|s| (s.base..s.base + s.len).contains(&(cell as usize)));
            let at = span.map(|s| s.to + cell as usize - s.base).unwrap();
            c.values[at] = v;
        };
        set(&mut capture, cell("$vol"), 37);
        set(&mut capture, cell("~tone"), 0.25f64.to_bits() as i64);
        for n in 0..3 {
            set(&mut capture, cell("%steps") + n, i64::from(n) - 1);
        }
        let at = capture
            .text_spans
            .iter()
            .find(|s| s.base == cell("@name") as usize);
        capture.texts[at.unwrap().to] = Text::from_str_cut("solo cello").0;
        let loaded = vec![vec!["$VOL 10".to_owned(), "@name strings".to_owned()]];
        let out = saved(&loaded, std::slice::from_ref(&vars), &capture);
        assert_eq!(
            out,
            [vec![
                "$vol 37",
                "@name solo cello",
                "~tone 0.25",
                "%steps -1 0 1"
            ]]
        );
        // What it writes restores to the same cells.
        let r = script.restore(&out[0]);
        assert!(r.ints.contains(&(cell("$vol"), 37)) && r.skipped.is_empty());
        assert_eq!(r.texts, [(cell("@name"), "solo cello".to_owned())]);
    }
}
