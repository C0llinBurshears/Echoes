//! What a session is made of: the recorded runs, checkpoints and boss tracks, and the file they are kept in.
//! Nothing here touches the game, so all of it is unit tested.
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

/// The three dimensions that start over; any other is not recorded.
pub const DIMS: [&str; 3] = ["minecraft:overworld", "minecraft:the_nether", "minecraft:the_end"];
pub const NO_TRACK: u16 = u16::MAX;

pub fn dim_index(id: &str) -> Option<u8> {
    DIMS.iter().position(|d| *d == id).map(|i| i as u8)
}

/// Where the player was on one tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub pos: [f32; 3],
    pub yaw: i16,
    pub pitch: i16,
    pub pose: u8,
    pub dim: u8,
}

/// Degrees kept in 16 bits.
pub fn pack_angle(a: f32) -> i16 {
    ((a.rem_euclid(360.0) / 360.0 * 65536.0).round() as i32 as u16) as i16
}
pub fn unpack_angle(a: i16) -> f32 {
    f32::from(a) * 360.0 / 65536.0
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Store {
    Block { dim: u8, pos: [i32; 3] },
    Ender,
}

/// One effect the player had on the world. `u32`s named after text are places in `Session::text`.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Block { dim: u8, pos: [i32; 3], state: u32 },
    Item { dim: u8, pos: [f64; 3], vel: [f64; 3], delay: u32, item: u32 },
    Put { at: Store, slot: u16, item: u32 },
    Take { at: Store, slot: u16, item: u32 },
    Equip { slot: u8, item: u32 },
    Swing,
    Hit { dim: u8, kind: u32, pos: [f64; 3], amount: f32, track: u16 },
    Shoot { dim: u8, kind: u32, pos: [f64; 3], vel: [f64; 3], nbt: Vec<u8> },
    Crystal { pos: [f64; 3] },
    /// Items picked up off the ground.
    Pick { dim: u8, pos: [f64; 3], item: u32 },
    /// An explosion: its look, sound and what it does to the player. The blocks it broke are events of their own.
    Blast { dim: u8, pos: [f64; 3], radius: f32 },
    Xp { dim: u8, pos: [f64; 3], amount: u32 },
    /// The fire at `from` burnt or lit a block, or went out. From itself, it was lit by lava.
    Burn { dim: u8, pos: [i32; 3], from: [i32; 3], old: u32, new: u32 },
    /// The run saw the fire here burn, from the event's tick on.
    Watch { dim: u8, pos: [i32; 3], until: u32 },
    /// The player got involved with the fire here, so it no longer burns as earlier runs saw it.
    Free { dim: u8, pos: [i32; 3] },
}

impl Event {
    /// The dimension and block the event needs loaded; none for one that only changes the copy.
    pub fn place(&self) -> Option<(u8, [i32; 3])> {
        let floor = |p: &[f64; 3]| p.map(|v| v.floor() as i32);
        match self {
            Event::Block { dim, pos, .. } | Event::Burn { dim, pos, .. } | Event::Free { dim, pos } => Some((*dim, *pos)),
            Event::Put { at: Store::Block { dim, pos }, .. }
            | Event::Take { at: Store::Block { dim, pos }, .. } => Some((*dim, *pos)),
            Event::Item { dim, pos, .. }
            | Event::Hit { dim, pos, .. }
            | Event::Pick { dim, pos, .. }
            | Event::Blast { dim, pos, .. }
            | Event::Xp { dim, pos, .. }
            | Event::Shoot { dim, pos, .. } => Some((*dim, floor(pos))),
            Event::Crystal { pos } => Some((2, floor(pos))),
            _ => None,
        }
    }
}

/// One recorded run. A run from a checkpoint starts at the checkpoint's tick: what came before is
/// the earlier run's to replay, so its items are not made twice.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Echo {
    pub number: u32,
    pub start: u32,
    pub frames: Vec<Frame>,
    pub events: Vec<(u32, Event)>,
}

impl Echo {
    pub fn frame(&self, t: u32) -> Option<&Frame> {
        self.frames.get(t.checked_sub(self.start)? as usize)
    }
    /// The last tick the copy is there.
    pub fn end(&self) -> u32 {
        self.start + (self.frames.len() as u32).saturating_sub(1)
    }
    /// Adds tick `t`'s frame; ticks the player missed repeat the one before.
    pub fn push_frame(&mut self, t: u32, frame: Frame) {
        let Some(at) = t.checked_sub(self.start) else { return };
        let at = at as usize;
        if self.frames.len() > at {
            self.frames[at] = frame;
            return;
        }
        let fill = self.frames.last().copied().unwrap_or(frame);
        self.frames.resize(at, fill);
        self.frames.push(frame);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Effect {
    pub id: u32,
    pub duration: i32,
    pub amplifier: i32,
}

/// The player as they were at a checkpoint.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Checkpoint {
    pub name: String,
    pub tick: u32,
    pub dim: u8,
    pub pos: [f64; 3],
    pub rot: [f32; 2],
    pub slots: Vec<(u32, u32)>,
    pub selected: u8,
    pub health: f32,
    pub absorption: f32,
    pub food: i32,
    pub saturation: f32,
    pub exhaustion: f32,
    pub levels: i32,
    pub progress: f32,
    pub effects: Vec<Effect>,
    pub ender: Vec<(u32, u32)>,
    pub mode: u8,
}

/// How a mob's track ends.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Fate {
    /// Nobody saw: the run that watched it was over first.
    #[default]
    Open,
    Died,
    /// Despawned, blew up, flew off.
    Left,
    /// Killed by the player, whose copy will do it again; without that copy it lives on.
    Slain,
}

/// Where a mob was from tick `t` until its next step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    pub t: u32,
    pub pos: [f32; 3],
    pub yaw: i16,
    pub head: i16,
    pub pitch: i16,
}

/// Something a mob did, and the run that saw it.
#[derive(Clone, Debug, PartialEq)]
pub struct Deed {
    pub t: u32,
    pub run: u32,
    pub event: Event,
}

/// A mob as it was when it was first met, and the path it took from there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub kind: u32,
    pub uuid: u128,
    pub dim: u8,
    pub start: u32,
    /// The last tick it was watched.
    pub end: u32,
    pub fate: Fate,
    pub nbt: Vec<u8>,
    pub steps: Vec<Step>,
    /// What it did to the world, and what it dropped.
    pub deeds: Vec<Deed>,
    /// When the world hurt it, by fire or a fall.
    pub hurts: Vec<u32>,
    /// The run whose player changed the mob's path here, when this is not how it went at first. The newest of
    /// a mob's tracks is the one it follows.
    pub branch: u32,
    /// The run that saw it last.
    pub by: u32,
    /// Its death is in full: nothing it dropped is left to chance.
    pub loot: bool,
    /// Everything that hurt it is known, so it lives exactly as long as it did.
    pub exact: bool,
    /// The run that made it was deleted.
    pub void: bool,
}

impl Track {
    /// The step in force at `t`; the first before it.
    pub fn index(&self, t: u32) -> usize {
        self.steps.partition_point(|s| s.t <= t).saturating_sub(1)
    }
    /// The same mob, from tick `t` on its own way, in run `run`.
    pub fn fork(&self, t: u32, run: u32) -> Self {
        let mut k = self.clone();
        // This tick's step is its own to take.
        k.steps.truncate(self.steps.partition_point(|s| s.t < t).max(1));
        k.deeds.retain(|d| d.t <= t);
        k.hurts.retain(|at| *at <= t);
        (k.end, k.fate, k.branch, k.by, k.loot, k.exact) = (t, Fate::Open, run, run, false, true);
        k
    }
    /// When it blew up.
    pub fn blast(&self) -> Option<u32> {
        self.deeds.iter().rev().find(|d| matches!(d.event, Event::Blast { .. })).map(|d| d.t)
    }
    /// Adds a step, unless the mob hardly moved.
    pub fn push(&mut self, step: Step) {
        if let Some(l) = self.steps.last() {
            let turned = |a: i16, b: i16| a.wrapping_sub(b).unsigned_abs() > 500;
            let still = dist2(l.pos.map(f64::from), step.pos.map(f64::from)) < 0.0004
                && !turned(l.yaw, step.yaw) && !turned(l.head, step.head) && !turned(l.pitch, step.pitch);
            if still || step.t <= l.t { return }
        }
        self.steps.push(step);
    }
}

pub fn dist2(a: [f64; 3], b: [f64; 3]) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    /// The time of day runs start at.
    pub clock: i64,
    pub next_number: u32,
    pub text: Vec<String>,
    index: HashMap<String, u32>,
    pub echoes: Vec<Echo>,
    pub checks: Vec<Checkpoint>,
    pub tracks: Vec<Track>,
    /// The checkpoint runs start from; empty for the start of the world.
    pub current: String,
    saved_text: usize,
}

impl Session {
    pub fn new(clock: i64) -> Self {
        let mut s = Self { clock, next_number: 1, ..Self::default() };
        s.intern("");
        s
    }
    pub fn intern(&mut self, text: &str) -> u32 {
        if let Some(i) = self.index.get(text) {
            return *i;
        }
        let i = self.text.len() as u32;
        self.text.push(text.to_owned());
        self.index.insert(text.to_owned(), i);
        i
    }
    pub fn find(&self, text: &str) -> Option<u32> {
        self.index.get(text).copied()
    }
    pub fn text(&self, i: u32) -> &str {
        self.text.get(i as usize).map_or("", String::as_str)
    }
    /// Deletes copy `number`; false when there is none. The others keep their numbers.
    pub fn remove(&mut self, number: u32) -> bool {
        let before = self.echoes.len();
        self.echoes.retain(|e| e.number != number);
        if self.echoes.len() == before { return false }
        self.unmake(number);
        true
    }
    /// Without run `number`, the mobs its player got involved with go the way they went before it.
    fn unmake(&mut self, number: u32) {
        for k in &mut self.tracks {
            if k.branch == number && number != 0 {
                k.void = true;
            } else if k.by == number && k.fate == Fate::Slain {
                k.fate = Fate::Open;
                let end = k.end;
                k.deeds.retain(|d| d.t + 3 < end || !matches!(d.event, Event::Item { .. } | Event::Xp { .. }));
                k.loot = false;
            }
        }
    }
    pub fn check(&self, name: &str) -> Option<&Checkpoint> {
        self.checks.iter().find(|c| c.name == name)
    }
    /// The track a boss of `kind` that appeared at `pos` belongs to, if one from an earlier run fits.
    pub fn match_track(&self, kind: u32, dim: u8, pos: [f64; 3], t: u32, taken: &[u16]) -> Option<u16> {
        self.tracks
            .iter()
            .enumerate()
            .filter(|(i, k)| k.kind == kind && k.dim == dim && !taken.contains(&(*i as u16)))
            .filter_map(|(i, k)| {
                let d = dist2(k.steps.get(k.index(t))?.pos.map(f64::from), pos);
                (d < 24.0 * 24.0).then_some((i as u16, d))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }
}

// ---- the file: a log of records, each `kind, length, body`, so a run is appended and not rewritten.

const MAGIC: &[u8; 8] = b"ECHOES02";

#[derive(Default)]
pub struct Out(pub Vec<u8>);
impl Out {
    pub fn u8(&mut self, v: u8) { self.0.push(v); }
    pub fn u16(&mut self, v: u16) { self.0.extend(v.to_le_bytes()); }
    pub fn i16(&mut self, v: i16) { self.0.extend(v.to_le_bytes()); }
    pub fn u32(&mut self, v: u32) { self.0.extend(v.to_le_bytes()); }
    pub fn i32(&mut self, v: i32) { self.0.extend(v.to_le_bytes()); }
    pub fn i64(&mut self, v: i64) { self.0.extend(v.to_le_bytes()); }
    pub fn f32(&mut self, v: f32) { self.0.extend(v.to_le_bytes()); }
    pub fn u64(&mut self, v: u64) { self.0.extend(v.to_le_bytes()); }
    pub fn f64(&mut self, v: f64) { self.0.extend(v.to_le_bytes()); }
    pub fn f64s(&mut self, v: [f64; 3]) { v.into_iter().for_each(|v| self.f64(v)); }
    pub fn f32s(&mut self, v: [f32; 3]) { v.into_iter().for_each(|v| self.f32(v)); }
    pub fn i32s(&mut self, v: [i32; 3]) { v.into_iter().for_each(|v| self.i32(v)); }
    pub fn bytes(&mut self, v: &[u8]) { self.u32(v.len() as u32); self.0.extend(v); }
    pub fn str(&mut self, v: &str) { self.bytes(v.as_bytes()); }
}

/// Reads what [`Out`] wrote; every read answers none past the end.
pub struct In<'a>(pub &'a [u8]);
impl<'a> In<'a> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, tail) = self.0.split_first_chunk::<N>()?;
        self.0 = tail;
        Some(*head)
    }
    pub fn u8(&mut self) -> Option<u8> { self.take::<1>().map(|b| b[0]) }
    pub fn u16(&mut self) -> Option<u16> { self.take().map(u16::from_le_bytes) }
    pub fn i16(&mut self) -> Option<i16> { self.take().map(i16::from_le_bytes) }
    pub fn u32(&mut self) -> Option<u32> { self.take().map(u32::from_le_bytes) }
    pub fn i32(&mut self) -> Option<i32> { self.take().map(i32::from_le_bytes) }
    pub fn i64(&mut self) -> Option<i64> { self.take().map(i64::from_le_bytes) }
    pub fn f32(&mut self) -> Option<f32> { self.take().map(f32::from_le_bytes) }
    pub fn u64(&mut self) -> Option<u64> { self.take().map(u64::from_le_bytes) }
    pub fn f64(&mut self) -> Option<f64> { self.take().map(f64::from_le_bytes) }
    pub fn f64s(&mut self) -> Option<[f64; 3]> { Some([self.f64()?, self.f64()?, self.f64()?]) }
    pub fn f32s(&mut self) -> Option<[f32; 3]> { Some([self.f32()?, self.f32()?, self.f32()?]) }
    pub fn i32s(&mut self) -> Option<[i32; 3]> { Some([self.i32()?, self.i32()?, self.i32()?]) }
    pub fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        let (head, tail) = self.0.split_at_checked(n)?;
        self.0 = tail;
        Some(head)
    }
    pub fn str(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }
}

fn put_store(o: &mut Out, at: Store) {
    match at {
        Store::Block { dim, pos } => { o.u8(dim); o.i32s(pos); }
        Store::Ender => o.u8(255),
    }
}
fn take_store(i: &mut In) -> Option<Store> {
    Some(match i.u8()? {
        255 => Store::Ender,
        dim => Store::Block { dim, pos: i.i32s()? },
    })
}

fn put_event(o: &mut Out, e: &Event) {
    match e {
        Event::Block { dim, pos, state } => { o.u8(0); o.u8(*dim); o.i32s(*pos); o.u32(*state); }
        Event::Item { dim, pos, vel, delay, item } => {
            o.u8(1); o.u8(*dim); o.f64s(*pos); o.f64s(*vel); o.u32(*delay); o.u32(*item);
        }
        Event::Put { at, slot, item } => { o.u8(2); put_store(o, *at); o.u16(*slot); o.u32(*item); }
        Event::Take { at, slot, item } => { o.u8(3); put_store(o, *at); o.u16(*slot); o.u32(*item); }
        Event::Equip { slot, item } => { o.u8(4); o.u8(*slot); o.u32(*item); }
        Event::Swing => o.u8(5),
        Event::Hit { dim, kind, pos, amount, track } => {
            o.u8(6); o.u8(*dim); o.u32(*kind); o.f64s(*pos); o.f32(*amount); o.u16(*track);
        }
        Event::Shoot { dim, kind, pos, vel, nbt } => {
            o.u8(7); o.u8(*dim); o.u32(*kind); o.f64s(*pos); o.f64s(*vel); o.bytes(nbt);
        }
        Event::Crystal { pos } => { o.u8(8); o.f64s(*pos); }
        Event::Pick { dim, pos, item } => { o.u8(9); o.u8(*dim); o.f64s(*pos); o.u32(*item); }
        Event::Blast { dim, pos, radius } => { o.u8(10); o.u8(*dim); o.f64s(*pos); o.f32(*radius); }
        Event::Burn { dim, pos, from, old, new } => { o.u8(12); o.u8(*dim); o.i32s(*pos); o.i32s(*from); o.u32(*old); o.u32(*new); }
        Event::Watch { dim, pos, until } => { o.u8(13); o.u8(*dim); o.i32s(*pos); o.u32(*until); }
        Event::Free { dim, pos } => { o.u8(14); o.u8(*dim); o.i32s(*pos); }
        Event::Xp { dim, pos, amount } => { o.u8(11); o.u8(*dim); o.f64s(*pos); o.u32(*amount); }
    }
}
fn take_event(i: &mut In) -> Option<Event> {
    Some(match i.u8()? {
        0 => Event::Block { dim: i.u8()?, pos: i.i32s()?, state: i.u32()? },
        1 => Event::Item { dim: i.u8()?, pos: i.f64s()?, vel: i.f64s()?, delay: i.u32()?, item: i.u32()? },
        2 => Event::Put { at: take_store(i)?, slot: i.u16()?, item: i.u32()? },
        3 => Event::Take { at: take_store(i)?, slot: i.u16()?, item: i.u32()? },
        4 => Event::Equip { slot: i.u8()?, item: i.u32()? },
        5 => Event::Swing,
        6 => Event::Hit { dim: i.u8()?, kind: i.u32()?, pos: i.f64s()?, amount: i.f32()?, track: i.u16()? },
        7 => Event::Shoot { dim: i.u8()?, kind: i.u32()?, pos: i.f64s()?, vel: i.f64s()?, nbt: i.bytes()?.to_vec() },
        8 => Event::Crystal { pos: i.f64s()? },
        9 => Event::Pick { dim: i.u8()?, pos: i.f64s()?, item: i.u32()? },
        10 => Event::Blast { dim: i.u8()?, pos: i.f64s()?, radius: i.f32()? },
        11 => Event::Xp { dim: i.u8()?, pos: i.f64s()?, amount: i.u32()? },
        12 => Event::Burn { dim: i.u8()?, pos: i.i32s()?, from: i.i32s()?, old: i.u32()?, new: i.u32()? },
        13 => Event::Watch { dim: i.u8()?, pos: i.i32s()?, until: i.u32()? },
        14 => Event::Free { dim: i.u8()?, pos: i.i32s()? },
        _ => return None,
    })
}

/// A change to a session, as the file keeps it.
pub enum Record<'a> {
    Echo(&'a Echo),
    Check(&'a Checkpoint),
    Track(u16, &'a Track),
    Undo,
    /// The copy with this number is deleted.
    Remove(u32),
    Current(&'a str),
}

fn body(r: &Record) -> (u8, Out) {
    let mut o = Out::default();
    let kind = match r {
        Record::Echo(e) => {
            o.u32(e.number); o.u32(e.start); o.u32(e.frames.len() as u32);
            for f in &e.frames { o.f32s(f.pos); o.i16(f.yaw); o.i16(f.pitch); o.u8(f.pose); o.u8(f.dim); }
            o.u32(e.events.len() as u32);
            for (t, e) in &e.events { o.u32(*t); put_event(&mut o, e); }
            2
        }
        Record::Check(c) => {
            o.str(&c.name); o.u32(c.tick); o.u8(c.dim); o.f64s(c.pos); o.f32(c.rot[0]); o.f32(c.rot[1]);
            o.u32(c.slots.len() as u32);
            for (s, i) in &c.slots { o.u32(*s); o.u32(*i); }
            o.u8(c.selected);
            for v in [c.health, c.absorption, c.saturation, c.exhaustion, c.progress] { o.f32(v); }
            o.i32(c.food); o.i32(c.levels);
            o.u32(c.effects.len() as u32);
            for e in &c.effects { o.u32(e.id); o.i32(e.duration); o.i32(e.amplifier); }
            o.u32(c.ender.len() as u32);
            for (s, i) in &c.ender { o.u32(*s); o.u32(*i); }
            o.u8(c.mode);
            3
        }
        Record::Track(i, t) => {
            o.u16(*i); o.u32(t.kind); o.u64((t.uuid >> 64) as u64); o.u64(t.uuid as u64); o.u8(t.dim);
            o.u32(t.start); o.u32(t.end); o.u8(t.fate as u8); o.bytes(&t.nbt); o.u32(t.steps.len() as u32);
            for s in &t.steps { o.u32(s.t); o.f32s(s.pos); o.i16(s.yaw); o.i16(s.head); o.i16(s.pitch); }
            // From here on since 0.3.0.
            o.u32(t.branch); o.u32(t.by);
            o.u8(u8::from(t.loot) | u8::from(t.exact) << 1 | u8::from(t.void) << 2);
            o.u32(t.hurts.len() as u32);
            for t in &t.hurts { o.u32(*t); }
            o.u32(t.deeds.len() as u32);
            for d in &t.deeds { o.u32(d.t); put_event(&mut o, &d.event); }
            // Since 0.4.0.
            for d in &t.deeds { o.u32(d.run); }
            4
        }
        Record::Undo => 5,
        Record::Remove(n) => { o.u32(*n); 7 }
        Record::Current(c) => { o.str(c); 6 }
    };
    (kind, o)
}

impl Session {
    fn read(&mut self, kind: u8, i: &mut In) -> Option<()> {
        match kind {
            0 => {
                self.clock = i.i64()?;
            }
            1 => while !i.0.is_empty() { let s = i.str()?; self.intern(&s); },
            2 => {
                let mut e = Echo { number: i.u32()?, start: i.u32()?, ..Echo::default() };
                for _ in 0..i.u32()? {
                    e.frames.push(Frame { pos: i.f32s()?, yaw: i.i16()?, pitch: i.i16()?, pose: i.u8()?, dim: i.u8()? });
                }
                for _ in 0..i.u32()? { e.events.push((i.u32()?, take_event(i)?)); }
                self.next_number = self.next_number.max(e.number + 1);
                self.echoes.push(e);
            }
            3 => {
                let mut c = Checkpoint { name: i.str()?, tick: i.u32()?, dim: i.u8()?, pos: i.f64s()?, rot: [i.f32()?, i.f32()?], ..Checkpoint::default() };
                for _ in 0..i.u32()? { c.slots.push((i.u32()?, i.u32()?)); }
                c.selected = i.u8()?;
                c.health = i.f32()?; c.absorption = i.f32()?; c.saturation = i.f32()?;
                c.exhaustion = i.f32()?; c.progress = i.f32()?;
                c.food = i.i32()?; c.levels = i.i32()?;
                for _ in 0..i.u32()? { c.effects.push(Effect { id: i.u32()?, duration: i.i32()?, amplifier: i.i32()? }); }
                for _ in 0..i.u32()? { c.ender.push((i.u32()?, i.u32()?)); }
                c.mode = i.u8()?;
                self.set_check(c);
            }
            4 => {
                let at = i.u16()? as usize;
                let mut t = Track {
                    kind: i.u32()?,
                    uuid: (u128::from(i.u64()?) << 64) | u128::from(i.u64()?),
                    dim: i.u8()?,
                    start: i.u32()?,
                    end: i.u32()?,
                    fate: match i.u8()? { 1 => Fate::Died, 2 => Fate::Left, 3 => Fate::Slain, _ => Fate::Open },
                    nbt: i.bytes()?.to_vec(),
                    ..Track::default()
                };
                for _ in 0..i.u32()? {
                    t.steps.push(Step { t: i.u32()?, pos: i.f32s()?, yaw: i.i16()?, head: i.i16()?, pitch: i.i16()? });
                }
                if let Some(branch) = i.u32() {
                    (t.branch, t.by) = (branch, i.u32()?);
                    let bits = i.u8()?;
                    (t.loot, t.exact, t.void) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0);
                    for _ in 0..i.u32()? { t.hurts.push(i.u32()?); }
                    for _ in 0..i.u32()? { t.deeds.push(Deed { t: i.u32()?, run: t.by, event: take_event(i)? }); }
                    for d in &mut t.deeds { d.run = i.u32().unwrap_or(d.run); }
                }
                if at >= self.tracks.len() { self.tracks.resize(at + 1, Track::default()) }
                self.tracks[at] = t;
            }
            5 => if let Some(e) = self.echoes.pop() { self.unmake(e.number) },
            6 => self.current = i.str()?,
            7 => { let n = i.u32()?; self.remove(n); }
            _ => {}
        }
        Some(())
    }

    pub fn set_check(&mut self, c: Checkpoint) {
        match self.checks.iter_mut().find(|o| o.name == c.name) {
            Some(old) => *old = c,
            None => self.checks.push(c),
        }
    }

    /// Starts a new file at `path`, replacing any other.
    pub fn create(&mut self, path: &Path) -> std::io::Result<()> {
        let mut o = Out::default();
        o.i64(self.clock);
        let mut file = MAGIC.to_vec();
        file.push(0);
        file.extend((o.0.len() as u32).to_le_bytes());
        file.extend(&o.0);
        if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
        self.saved_text = 0;
        std::fs::write(path, file)
    }

    /// Appends records, after the text they name.
    pub fn append(&mut self, path: &Path, records: &[Record]) -> std::io::Result<()> {
        self.write(path, records.iter().map(body).collect())
    }
    /// Appends the run just added and the tracks it made longer.
    pub fn append_run(&mut self, path: &Path, grown: &std::collections::HashSet<u16>) -> std::io::Result<()> {
        let mut all: Vec<_> = self.tracks.iter().enumerate().map(|(i, t)| (i as u16, t))
            .filter(|(i, _)| grown.contains(i)).map(|(i, t)| body(&Record::Track(i, t))).collect();
        all.extend(self.echoes.last().map(|e| body(&Record::Echo(e))));
        self.write(path, all)
    }
    fn write(&mut self, path: &Path, records: Vec<(u8, Out)>) -> std::io::Result<()> {
        let mut buf = Vec::new();
        let mut add = |kind: u8, o: Out| {
            buf.push(kind);
            buf.extend((o.0.len() as u32).to_le_bytes());
            buf.extend(o.0);
        };
        if self.saved_text < self.text.len() {
            let mut o = Out::default();
            self.text[self.saved_text..].iter().for_each(|t| o.str(t));
            add(1, o);
        }
        for (kind, o) in records { add(kind, o); }
        std::fs::OpenOptions::new().append(true).open(path)?.write_all(&buf)?;
        self.saved_text = self.text.len();
        Ok(())
    }

    /// Reads a file. A record cut short by a crash ends the read, and is cut from the file.
    pub fn load(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let mut rest = bytes.strip_prefix(MAGIC.as_slice())?;
        let mut s = Self { next_number: 1, ..Self::default() };
        let mut good = MAGIC.len();
        let mut any = false;
        while !rest.is_empty() {
            let mut i = In(rest);
            let (Some(kind), Some(b)) = (i.u8(), i.bytes()) else { break };
            if s.read(kind, &mut In(b)).is_none() { break }
            any = true;
            good += rest.len() - i.0.len();
            rest = i.0;
        }
        if good < bytes.len() {
            let _ = std::fs::OpenOptions::new().write(true).open(path).and_then(|f| f.set_len(good as u64));
        }
        s.saved_text = s.text.len();
        any.then_some(s)
    }
}

/// `m:ss.t` for a tick count.
pub fn clock(t: u32) -> String {
    format!("{}:{:02}.{}", t / 1200, t / 20 % 60, t % 20 / 2)
}

/// Counts per kind of item before and after a tick, and how many of each the player moved: positive into
/// the container. Only what left one side and reached the other counts, so a furnace burning its
/// fuel or a hopper filling a chest is not the player's doing.
pub fn moved(container: i64, player: i64) -> i64 {
    match (container.signum(), player.signum()) {
        (1, -1) => container.min(-player),
        (-1, 1) => -((-container).min(player)),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(x: f32) -> Frame {
        Frame { pos: [x, 64.0, 0.0], yaw: 5, pitch: -9, pose: 1, dim: 0 }
    }
    fn step(t: u32, x: f32) -> Step {
        Step { t, pos: [x, 1.0, 1.0], yaw: 2, head: 3, pitch: 4 }
    }
    fn file(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("echoes-{}-{name}", std::process::id()))
    }
    fn sample() -> Session {
        let mut s = Session::new(6000);
        let stone = s.intern("minecraft:stone");
        let mut e = Echo { number: 7, start: 101, ..Echo::default() };
        e.push_frame(101, frame(0.0));
        e.push_frame(104, frame(3.0));
        let at = Store::Block { dim: 1, pos: [4, -5, 6] };
        for (t, ev) in [
            Event::Block { dim: 0, pos: [1, 2, 3], state: stone },
            Event::Item { dim: 2, pos: [0.1; 3], vel: [0.2; 3], delay: 20, item: stone },
            Event::Put { at, slot: 9, item: stone },
            Event::Take { at: Store::Ender, slot: 1, item: stone },
            Event::Equip { slot: 5, item: 0 },
            Event::Swing,
            Event::Hit { dim: 0, kind: stone, pos: [1.0; 3], amount: 6.5, track: 3 },
            Event::Shoot { dim: 0, kind: stone, pos: [1.0; 3], vel: [2.0; 3], nbt: vec![1, 2, 3] },
            Event::Crystal { pos: [9.0; 3] },
            Event::Pick { dim: 1, pos: [4.5; 3], item: stone },
            Event::Blast { dim: 0, pos: [2.5; 3], radius: 3.0 },
            Event::Xp { dim: 0, pos: [2.5; 3], amount: 5 },
            Event::Burn { dim: 1, pos: [1, 2, 3], from: [1, -2, 3], old: stone, new: 0 },
            Event::Watch { dim: 1, pos: [1, 2, 3], until: 90 },
            Event::Free { dim: 1, pos: [1, 2, 3] },
        ].into_iter().enumerate() {
            e.events.push((101 + t as u32 / 3, ev));
        }
        s.echoes.push(e);
        s.next_number = 8;
        s.set_check(Checkpoint { name: "fort".into(), tick: 100, slots: vec![(0, stone), (40, stone)], effects: vec![Effect { id: stone, duration: 9, amplifier: 1 }], health: 13.5, ender: vec![(3, stone)], mode: 1, ..Checkpoint::default() });
        s.tracks.push(Track { kind: stone, uuid: 7 << 70 | 5, dim: 1, start: 50, end: 60, fate: Fate::Died, nbt: vec![1, 2], steps: vec![step(50, 1.0)], deeds: vec![Deed { t: 60, run: 3, event: Event::Blast { dim: 1, pos: [1.0; 3], radius: 6.0 } }], hurts: vec![55], by: 7, loot: true, ..Track::default() });
        s.current = "fort".into();
        s
    }
    fn write(s: &mut Session, p: &Path) {
        s.create(p).unwrap();
        let c = s.clone();
        s.append(p, &[Record::Echo(&c.echoes[0]), Record::Check(&c.checks[0]), Record::Track(0, &c.tracks[0]), Record::Current("fort")]).unwrap();
    }

    #[test]
    fn a_session_reads_back_as_it_was_written() {
        let p = file("round");
        let mut s = sample();
        write(&mut s, &p);
        assert_eq!(Session::load(&p).unwrap(), s);
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn a_cut_record_is_dropped_and_later_runs_still_append() {
        let p = file("cut");
        let mut s = sample();
        write(&mut s, &p);
        let len = std::fs::metadata(&p).unwrap().len();
        std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_len(len - 2).unwrap();
        let mut back = Session::load(&p).unwrap();
        assert_eq!(back.echoes, s.echoes);
        assert_eq!(back.current, "", "the last record was the cut one");
        let e = Echo { number: 8, ..Echo::default() };
        back.append(&p, &[Record::Echo(&e)]).unwrap();
        assert_eq!(Session::load(&p).unwrap().echoes.len(), 2);
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn undo_takes_back_the_last_run_but_not_its_number() {
        let p = file("undo");
        let mut s = sample();
        write(&mut s, &p);
        s.append(&p, &[Record::Undo]).unwrap();
        let back = Session::load(&p).unwrap();
        assert!(back.echoes.is_empty());
        assert_eq!(back.next_number, 8);
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn a_struck_mob_takes_a_new_path_that_goes_with_its_run() {
        let p = file("fork");
        let mut s = sample();
        write(&mut s, &p);
        let mut k = s.tracks[0].clone();
        k.steps.extend([step(54, 2.0), step(58, 3.0)]);
        let mut f = k.fork(54, 9);
        assert_eq!((f.steps.len(), f.end, f.fate, f.blast()), (1, 54, Fate::Open, None), "what came after is open again");
        assert!(f.hurts.is_empty() && f.exact && !f.loot);
        assert_eq!(k.blast(), Some(60), "the first path is kept");
        f.fate = Fate::Slain;
        k.by = 9;
        k.fate = Fate::Slain;
        k.deeds = [(20, 1), (59, 5)].map(|(t, amount)| Deed { t, run: 9, event: Event::Xp { dim: 1, pos: [0.0; 3], amount } }).to_vec();
        let run = Echo { number: 9, ..Echo::default() };
        s.append(&p, &[Record::Track(0, &k), Record::Track(1, &f), Record::Echo(&run), Record::Undo]).unwrap();
        let back = Session::load(&p).unwrap();
        assert!(back.tracks[1].void && !back.tracks[0].void);
        assert_eq!((back.tracks[0].fate, back.tracks[0].deeds.len()), (Fate::Open, 1), "who it killed lives on");
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn a_copy_is_deleted_by_its_number_and_stays_deleted() {
        let p = file("remove");
        let mut s = sample();
        write(&mut s, &p);
        let next = Echo { number: 8, ..Echo::default() };
        s.append(&p, &[Record::Echo(&next), Record::Remove(7)]).unwrap();
        let mut back = Session::load(&p).unwrap();
        assert_eq!(back.echoes.iter().map(|e| e.number).collect::<Vec<_>>(), [8]);
        assert!(!back.remove(7) && back.remove(8));
        assert_eq!(back.next_number, 9, "numbers are not used again");
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn a_run_from_a_checkpoint_only_exists_after_it() {
        let s = sample();
        let e = &s.echoes[0];
        assert!(e.frame(100).is_none());
        assert_eq!(e.frame(101), Some(&frame(0.0)));
        assert_eq!(e.frame(103), Some(&frame(0.0)), "missed ticks hold still");
        assert_eq!(e.frame(104), Some(&frame(3.0)));
        assert!(e.frame(105).is_none());
        assert_eq!(e.end(), 104);
    }
    #[test]
    fn only_items_that_changed_hands_count() {
        assert_eq!(moved(5, -5), 5);
        assert_eq!(moved(-3, 3), -3);
        assert_eq!(moved(5, -2), 2, "a hopper brought the other three");
        assert_eq!(moved(-1, 0), 0, "a furnace burnt it");
        assert_eq!(moved(4, 4), 0);
    }
    #[test]
    fn a_boss_finds_its_own_track() {
        let mut s = sample();
        s.tracks.push(Track { kind: 1, dim: 1, start: 50, steps: vec![step(50, 10.0)], ..Track::default() });
        assert_eq!(s.match_track(1, 1, [9.0, 1.0, 1.0], 52, &[]), Some(1));
        assert_eq!(s.match_track(1, 1, [9.0, 1.0, 1.0], 52, &[1]), Some(0));
        assert_eq!(s.match_track(1, 1, [99.0, 1.0, 1.0], 52, &[]), None);
        assert_eq!(s.match_track(1, 0, [9.0, 1.0, 1.0], 52, &[]), None);
    }
    #[test]
    fn a_track_keeps_only_moves_and_holds_between_them() {
        let mut t = Track::default();
        for (at, x) in [(10, 0.0), (12, 0.001), (14, 1.0), (16, 1.0), (30, 2.0)] { t.push(step(at, x)) }
        assert_eq!(t.steps.iter().map(|s| s.t).collect::<Vec<_>>(), [10, 14, 30]);
        assert_eq!([5, 10, 13, 14, 29, 30, 99].map(|at| t.index(at)), [0, 0, 0, 1, 1, 2, 2]);
    }
    #[test]
    fn angles_and_clock() {
        for a in [-179.0f32, -90.0, 0.0, 45.5, 179.0] {
            assert!((unpack_angle(pack_angle(a)) - a).abs() < 0.01, "{a}");
        }
        assert_eq!(clock(0), "0:00.0");
        assert_eq!(clock(5 * 1200 + 8 * 20 + 10), "5:08.5");
    }
}
