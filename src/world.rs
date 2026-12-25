//! Everything in the world that isn't the player: the blocks, put back as they were when a run starts over,
//! and the mobs, which are recorded the first time they are met and take the same path ever after.
use crate::game::{dim_named, put_nbt, take_nbt};
use crate::model::*;
use mod_api::*;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Dimension and chunk.
pub type Key = (u8, i32, i32);
pub fn chunk_of(dim: u8, pos: [i32; 3]) -> Key {
    (dim, pos[0] >> 4, pos[2] >> 4)
}
pub fn block_at(p: [f64; 3]) -> [i32; 3] {
    p.map(|v| v.floor() as i32)
}

pub struct Change<S = BlockState> {
    pub dim: u8,
    pub pos: [i32; 3],
    pub old: S,
    pub data: Option<Compound>,
}
/// Every block that changed since the last look, whoever did it. Apart from the mod's state, as copies change
/// blocks while that is locked.
pub static CHANGES: Mutex<Vec<Change>> = Mutex::new(Vec::new());
/// Whether a loop runs, so changes are worth keeping.
pub static LISTEN: AtomicBool = AtomicBool::new(false);
/// Blocks are being put back: not a change.
static QUIET: AtomicBool = AtomicBool::new(false);
/// The mod itself is making an entity: let it in.
pub static SUMMONING: AtomicBool = AtomicBool::new(false);
/// Mobs that die as they did before: what they dropped is in their tracks.
static LOOT_KNOWN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
pub fn loot_known(entity: u32) -> bool {
    LOOT_KNOWN.lock().is_ok_and(|k| k.contains(&entity))
}
pub enum Loot {
    Items(Vec<ItemDrop>),
    Xp(u32),
}
/// What mobs dropped since the last look, by entity. Like `CHANGES`, copies kill while the state is locked.
pub static LOOT: Mutex<Vec<(u32, Loot)>> = Mutex::new(Vec::new());
pub fn dropped(entity: u32, loot: impl FnOnce() -> Loot) {
    if LISTEN.load(Relaxed) && let Ok(mut all) = LOOT.lock() { all.push((entity, loot())) }
}
/// The player was killed while the copies acted; the death is dealt with when they are done.
pub static FELL: AtomicBool = AtomicBool::new(false);

pub fn changed(change: impl FnOnce() -> Option<Change>) {
    if LISTEN.load(Relaxed) && !QUIET.load(Relaxed)
        && let Some(c) = change()
        && let Ok(mut all) = CHANGES.lock()
    {
        all.push(c);
    }
}

pub fn summon(host: &mut dyn ServerHost, dim: u8, kind: &str, pos: [f64; 3], nbt: Compound) -> Option<EntityRef> {
    SUMMONING.store(true, Relaxed);
    let id = host.summon(DIMS[usize::from(dim)], kind, pos, nbt);
    SUMMONING.store(false, Relaxed);
    host.entity(id?)
}

type Block<S> = (S, Option<Compound>);

/// What each block that ever changed was when the loop began.
pub struct Undo<S = BlockState> {
    base: HashMap<Key, HashMap<[i32; 3], Block<S>>>,
    /// Chunks changed since they were last put back.
    dirty: HashSet<Key>,
    /// Chunks waiting to be put back: those not loaded wait until they are.
    due: HashSet<Key>,
    unsaved: Vec<(u8, [i32; 3])>,
    /// The same from a checkpoint on: with it, going back there doesn't lead through the beginning.
    pub late: Option<Box<Undo<S>>>,
}

const MAGIC: &[u8; 8] = b"ECHUNDO1";

impl<S> Default for Undo<S> {
    fn default() -> Self {
        Self { base: HashMap::new(), dirty: HashSet::new(), due: HashSet::new(), unsaved: Vec::new(), late: None }
    }
}
impl<S: Clone> Undo<S> {
    pub fn knows(&self, dim: u8, pos: [i32; 3]) -> bool {
        self.base.get(&chunk_of(dim, pos)).is_some_and(|c| c.contains_key(&pos)) && self.late.as_ref().is_none_or(|l| l.knows(dim, pos))
    }
    pub fn note(&mut self, c: Change<S>) {
        if let Some(late) = &mut self.late {
            late.note(Change { dim: c.dim, pos: c.pos, old: c.old.clone(), data: c.data.clone() });
        }
        let key = chunk_of(c.dim, c.pos);
        self.dirty.insert(key);
        if let std::collections::hash_map::Entry::Vacant(e) = self.base.entry(key).or_default().entry(c.pos) {
            e.insert((c.old, c.data));
            self.unsaved.push((c.dim, c.pos));
        }
    }
    /// From here every changed chunk goes back to how it was.
    fn turn_back(&mut self) {
        match &mut self.late {
            // Those chunks still differ from the beginning, so here they stay marked.
            Some(late) => late.turn_back(),
            None => self.due.extend(self.dirty.drain()),
        }
    }
    pub fn waits(&self, key: Key) -> bool {
        self.due.contains(&key) || self.late.as_ref().is_some_and(|l| l.waits(key))
    }
}

impl Undo {
    pub fn drain(&mut self) {
        let all = CHANGES.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default();
        for c in all { self.note(c) }
    }
    pub fn rewind(&mut self) {
        self.drain();
        self.turn_back();
    }
    /// Whether a loaded chunk of `level` still has to be put back.
    pub fn busy(&self, host: &dyn ServerHost, level: LevelRef, dim: u8) -> bool {
        self.due.iter().any(|k| k.0 == dim && level.is_loaded(host, [k.1 * 16, 64, k.2 * 16]))
            || self.late.as_ref().is_some_and(|l| l.busy(host, level, dim))
    }
    /// Puts back the loaded chunks of the level in place, some thousands of blocks a tick.
    pub fn put_back(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8) {
        self.put_some_back(host, level, dim, &mut 60_000);
        if let Some(late) = &mut self.late { late.put_some_back(host, level, dim, &mut 60_000) }
    }
    /// Every block with something in it that the loop has changed, as it is at the checkpoint: a furnace goes on
    /// burning without a word.
    pub fn look(&mut self, host: &dyn Host, level: LevelRef, dim: u8) {
        let Some(late) = &mut self.late else { return };
        for pos in self.base.iter().filter(|(k, _)| k.0 == dim).flat_map(|(_, c)| c.keys()) {
            if late.knows(dim, *pos) { continue }
            let (Some(old), Some(b)) = (level.block_state(host, *pos), host.block_entity(level, *pos)) else { continue };
            if let Some(data) = b.data(host) { late.note(Change { dim, pos: *pos, old, data: Some(data) }) }
        }
    }
    fn put_some_back(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8, budget: &mut i32) {
        if self.due.is_empty() { return }
        let ready: Vec<Key> = self.due.iter().copied()
            .filter(|k| k.0 == dim && level.is_loaded(host, [k.1 * 16, 64, k.2 * 16])).collect();
        let flags = BlockUpdateFlags::CLIENTS | BlockUpdateFlags::KNOWN_SHAPE | BlockUpdateFlags::SUPPRESS_DROPS
            | BlockUpdateFlags::SKIP_BLOCK_ENTITY_SIDE_EFFECTS | BlockUpdateFlags::SKIP_ON_PLACE;
        let fire = host.block_key("minecraft:fire");
        QUIET.store(true, Relaxed);
        for key in ready {
            if *budget <= 0 { break }
            for (pos, (state, data)) in self.base.get(&key).into_iter().flatten() {
                *budget -= 1;
                if level.block_state(host, *pos) != Some(*state) {
                    *budget -= 5;
                    let _ = level.set_block(host, *pos, *state, flags);
                    // Put back like this it has no tick coming, and would burn forever. The mod's own hook only
                    // sets the next one, as the state is locked.
                    if fire == Some(state.block()) { level.block_tick(host, *pos); }
                }
                if let Some(data) = data
                    && let Some(b) = host.block_entity(level, *pos)
                {
                    *budget -= 5;
                    let _ = b.replace_data(host, data.clone());
                }
            }
            self.due.remove(&key);
        }
        QUIET.store(false, Relaxed);
    }

    /// Adds what is new to the file: the world keeps its changes when the game closes, so this must too.
    pub fn save(&mut self, host: &dyn Host, path: &Path) -> std::io::Result<()> {
        self.drain();
        if self.unsaved.is_empty() { return Ok(()) }
        let mut o = Out::default();
        for (dim, pos) in &self.unsaved {
            let Some((state, data)) = self.base.get(&chunk_of(*dim, *pos)).and_then(|c| c.get(pos)) else { continue };
            let Some(name) = host.block_state_string(*state) else { continue };
            let mut one = Out::default();
            one.u8(*dim);
            one.i32s(*pos);
            one.str(&name);
            if let Some(d) = data { put_nbt(&mut one, &Tag::Compound(d.clone())) }
            o.bytes(&one.0);
        }
        let new = !path.exists();
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        if new { f.write_all(MAGIC)? }
        f.write_all(&o.0)?;
        self.unsaved.clear();
        Ok(())
    }
    pub fn load(host: &dyn Host, path: &Path) -> Self {
        let mut u = Self::default();
        let bytes = std::fs::read(path).unwrap_or_default();
        let mut i = In(bytes.strip_prefix(MAGIC.as_slice()).unwrap_or_default());
        let mut states: HashMap<String, Option<BlockState>> = HashMap::new();
        while let Some(one) = i.bytes() {
            let mut one = In(one);
            let (Some(dim), Some(pos), Some(name)) = (one.u8(), one.i32s(), one.str()) else { break };
            let Some(old) = *states.entry(name).or_insert_with_key(|n| host.block_state_id(n)) else { continue };
            let data = match take_nbt(&mut one, 0) { Some(Tag::Compound(c)) => Some(c), _ => None };
            u.note(Change { dim, pos, old, data });
        }
        u.unsaved.clear();
        u
    }
}

// ---- mobs

pub const WITHER: &str = "minecraft:wither";
pub const DRAGON: &str = "minecraft:ender_dragon";
/// The copies' own bodies, which the game counts as mobs.
pub const BODY: &str = "minecraft:mannequin";
/// These go on fighting while they walk their path, and hitting one doesn't take it off it: that is how a
/// hundred copies' blows add up on the same boss.
const FIGHTERS: [&str; 3] = [WITHER, "minecraft:warden", "minecraft:elder_guardian"];
/// Every other tick is as often as a client is sent a mob's place anyway.
const EVERY: u32 = 2;

/// Hurts that a mob on its path is spared unless they are part of it: where it stands is not of its choosing.
const SPARED: [&str; 8] = ["fall", "in_wall", "cramming", "drown", "on_fire", "freeze", "dry_out", "fly_into_wall"];
/// How long a creeper hisses.
const FUSE: u32 = 30;

/// What a copy's blow does to a mob.
#[derive(Clone, Copy, PartialEq)]
pub enum Force {
    Full,
    /// The mob dies when its path ends, and no sooner.
    Spare,
    /// A newer run got involved with the mob, so it is that run's.
    None,
}

/// What a blow does to a mob.
#[derive(Debug, PartialEq)]
pub enum Blow {
    /// It is on its own, so whatever happens happens.
    Real,
    /// On its path, which this is part of: it shows and does no more.
    Shown,
    Spared,
    /// Something new, which takes it off its path.
    New,
}

struct Live {
    entity: EntityRef,
    dim: u8,
    track: u16,
    /// Past the end of what is known, or taken off it by the player: on its own, and recorded.
    new: bool,
    /// A boss that outlived its killer's copy: on its own, and not recorded.
    free: bool,
    /// Its mind is to be given back.
    wake: bool,
    /// Its fuse was lit.
    lit: bool,
    step: usize,
}

#[derive(Default)]
pub struct Mobs {
    live: Vec<Live>,
    known: HashMap<u128, u16>,
    /// The entities on their path, which the game must not despawn.
    held: HashSet<u32>,
    /// Those that are gone for this run.
    dead: HashSet<u16>,
    /// The tracks of those that died while they were recorded, whose things may fall a moment later.
    gone: HashMap<u32, u16>,
    /// Boats and carts made in this run.
    pub vehicles: HashSet<u32>,
    /// Tracks this run added to, to save with it.
    pub grown: HashSet<u16>,
    /// When the player or a copy last hurt each.
    hurt: HashMap<u16, u32>,
    /// How the tracks were when the run began, for a run that is thrown away.
    before: Vec<Mark>,
    /// The player, whose kills the copies' are.
    pub killer: Option<EntityRef>,
    grown_before: HashSet<u16>,
}

/// Where a track stood when a run began.
struct Mark {
    steps: usize,
    deeds: usize,
    hurts: usize,
    end: u32,
    by: u32,
    fate: Fate,
    loot: bool,
}

/// Something at a checkpoint that a level's blocks don't hold.
#[derive(Clone)]
pub struct Thing {
    dim: u8,
    kind: String,
    pos: [f64; 3],
    nbt: Compound,
    what: What,
}
#[derive(Clone)]
enum What {
    Mob { track: u16, free: bool },
    Vehicle,
    Loose,
}
/// What a run leaves lying or flying about.
fn loose(kind: &str) -> bool {
    matches!(kind.trim_start_matches("minecraft:"),
        "item" | "experience_orb" | "arrow" | "spectral_arrow" | "trident" | "snowball" | "egg" | "ender_pearl"
        | "eye_of_ender" | "splash_potion" | "lingering_potion" | "experience_bottle" | "firework_rocket" | "fireball"
        | "small_fireball" | "dragon_fireball" | "wither_skull" | "wind_charge" | "breeze_wind_charge" | "shulker_bullet"
        | "llama_spit" | "tnt" | "falling_block" | "area_effect_cloud" | "evoker_fangs" | "mannequin")
}

pub fn fighter(kind: &str) -> bool {
    FIGHTERS.contains(&kind)
}
fn pause(host: &mut dyn ServerHost, e: EntityRef, on: bool) {
    if let Some(m) = host.mob(e) { let _ = m.set_ai_paused(host, on); }
}

fn judge(k: &Track, kind: &str, mine: bool, replayed: bool, t: u32) -> Blow {
    if mine {
        Blow::New
    } else if replayed || k.hurts.iter().any(|h| h.abs_diff(t) < 20) {
        Blow::Shown
    } else if SPARED.contains(&kind.trim_start_matches("minecraft:")) {
        Blow::Spared
    } else {
        Blow::New
    }
}

/// Kills a mob the way its track ends. What it drops is in the track, if it is known.
fn finish(host: &mut dyn ServerHost, e: EntityRef, k: &Track, killer: Option<EntityRef>) {
    let slain = k.fate == Fate::Slain;
    if k.loot && let Ok(mut known) = LOOT_KNOWN.lock() { known.push(e.id()) }
    e.set_invulnerable_time(host, 0);
    let how = if slain { "minecraft:player_attack" } else { "minecraft:generic_kill" };
    e.hurt(host, how, 100_000.0, None, if slain { killer } else { None });
}
fn light(host: &mut dyn ServerHost, e: EntityRef, on: bool) {
    // A fuse that never burns down by itself: the blast is in the track.
    let fuse = if on { i16::MAX } else { FUSE as i16 };
    let _ = e.merge_nbt(host, [("ignited".into(), Tag::Byte(i8::from(on))), ("Fuse".into(), Tag::Short(fuse))].into_iter().collect());
    pause(host, e, on);
}

impl Mobs {
    pub fn learn(&mut self, s: &Session) {
        self.known = s.tracks.iter().enumerate().filter(|(_, t)| !t.void).map(|(i, t)| (t.uuid, i as u16)).collect();
    }
    pub fn knows(&self, uuid: u128) -> bool {
        self.known.contains_key(&uuid)
    }
    pub fn restart(&mut self) {
        self.live.clear();
        self.held.clear();
        self.dead.clear();
        self.hurt.clear();
        self.gone.clear();
        if let Ok(mut known) = LOOT_KNOWN.lock() { known.clear() }
    }
    /// A run begins: remembers where every track stands.
    pub fn mark(&mut self, s: &Session) {
        self.before = s.tracks.iter().map(|t| Mark {
            steps: t.steps.len(), deeds: t.deeds.len(), hurts: t.hurts.len(), end: t.end, by: t.by, fate: t.fate, loot: t.loot,
        }).collect();
        self.grown_before = self.grown.clone();
    }
    /// The run is thrown away, and what it saw of the mobs with it.
    pub fn forget_run(&mut self, s: &mut Session) {
        s.tracks.truncate(self.before.len());
        for (t, m) in s.tracks.iter_mut().zip(&self.before) {
            // Deleting a copy has already changed the end of what it killed.
            if t.steps.len() == m.steps && t.end == m.end { continue }
            t.steps.truncate(m.steps);
            t.deeds.truncate(m.deeds);
            t.hurts.truncate(m.hurts);
            (t.end, t.by, t.fate, t.loot) = (m.end, m.by, m.fate, m.loot);
        }
        self.grown = self.grown_before.clone();
        self.learn(s);
    }
    pub fn struck(&mut self, track: u16, t: u32) {
        self.hurt.insert(track, t);
    }
    pub fn holds(&self, id: u32) -> bool {
        self.held.contains(&id)
    }
    pub fn track_of(&self, id: u32) -> Option<u16> {
        self.live.iter().find(|l| l.entity.id() == id).map(|l| l.track)
    }
    /// The path in force of the mob `track` belongs to.
    pub fn newest(&self, s: &Session, track: u16) -> u16 {
        s.tracks.get(usize::from(track)).and_then(|t| self.known.get(&t.uuid)).copied().unwrap_or(track)
    }
    /// The entity of a track, and what a blow of run `run` does to it.
    pub fn entity_of(&self, s: &Session, track: u16, dim: u8, run: u32) -> Option<(EntityRef, Force)> {
        let track = self.newest(s, track);
        let l = self.live.iter().find(|l| l.track == track && l.dim == dim)?;
        let k = s.tracks.get(usize::from(track))?;
        Some((l.entity, if fighter(s.text(k.kind)) {
            Force::Full
        } else if k.branch > run {
            Force::None
        } else if !l.new && !l.free && k.exact {
            Force::Spare
        } else {
            Force::Full
        }))
    }
    /// The player got involved with a mob, so it leaves its path. What it does from here on is recorded, and is its
    /// path in every later run.
    pub fn divert(&mut self, s: &mut Session, id: u32, t: u32) {
        let Some(l) = self.live.iter_mut().find(|l| l.entity.id() == id && !l.new && !l.free) else { return };
        let Some(k) = s.tracks.get(usize::from(l.track)) else { return };
        if fighter(s.text(k.kind)) || s.tracks.len() >= usize::from(NO_TRACK) { return }
        let fork = k.fork(t, s.next_number);
        let track = s.tracks.len() as u16;
        self.known.insert(fork.uuid, track);
        s.tracks.push(fork);
        self.grown.insert(track);
        self.held.remove(&id);
        (l.track, l.new, l.wake) = (track, true, true);
    }
    /// The track being recorded of the mob with this id, if one is; a boss' deeds are the run's.
    pub fn author(&self, s: &Session, id: u32) -> Option<u16> {
        let track = self.live.iter().find(|l| l.entity.id() == id && l.new).map(|l| l.track).or_else(|| self.gone.get(&id).copied())?;
        s.tracks.get(usize::from(track)).filter(|k| !fighter(s.text(k.kind))).map(|_| track)
    }
    pub fn author_by_uuid(&self, s: &Session, uuid: u128) -> Option<u16> {
        let track = *self.known.get(&uuid)?;
        let l = self.live.iter().find(|l| l.track == track)?;
        self.author(s, l.entity.id())
    }
    pub fn deed(&mut self, s: &mut Session, track: u16, t: u32, e: Event) {
        let run = s.next_number;
        if let Some(k) = s.tracks.get_mut(usize::from(track)) {
            k.deeds.push(Deed { t, run, event: e });
            self.grown.insert(track);
        }
    }
    /// What a blow means for a mob, before it lands. `kind` is the damage type.
    pub fn blow(&self, s: &Session, id: u32, kind: &str, mine: bool, replayed: bool, t: u32) -> Blow {
        let Some(l) = self.live.iter().find(|l| l.entity.id() == id && !l.new && !l.free) else { return Blow::Real };
        let Some(k) = s.tracks.get(usize::from(l.track)).filter(|k| !fighter(s.text(k.kind))) else { return Blow::Real };
        judge(k, kind, mine, replayed, t)
    }
    /// The world hurt a mob that is being recorded.
    pub fn hurt_by_world(&mut self, s: &mut Session, id: u32, t: u32) {
        if let Some(track) = self.author(s, id)
            && let Some(k) = s.tracks.get_mut(usize::from(track))
            && k.hurts.last().is_none_or(|l| l + 5 < t)
        {
            k.hurts.push(t);
        }
    }
    pub fn let_all_go(&mut self, host: &mut dyn ServerHost) {
        self.held.clear();
        for l in self.live.drain(..) { pause(host, l.entity, false) }
    }

    /// Takes away what the last run left: every mob comes back from its track, and items from the copies.
    /// False when the level can't be read this tick.
    /// What moves about in a level now, to be put there again by `revive`.
    pub fn things(&self, host: &mut dyn ServerHost, level: LevelRef, dim: u8) -> Vec<Thing> {
        let mut out = Vec::new();
        for e in level.all_entities(host).unwrap_or_default() {
            let Some(kind) = e.kind(host).map(|k| k.id(host)) else { continue };
            let what = if let Some(l) = self.live.iter().find(|l| l.entity == e) {
                What::Mob { track: l.track, free: l.free }
            } else if self.vehicles.contains(&e.id()) {
                What::Vehicle
            } else if loose(&kind) && kind != BODY {
                What::Loose
            } else {
                continue;
            };
            if e.is_alive(host) == Some(false) { continue }
            let (Some(pos), Some(mut nbt)) = (e.position(host), e.nbt(host)) else { continue };
            for key in ["Passengers", "leash", "Pos", "id"] { nbt.remove(&key.into()); }
            out.push(Thing { dim, kind, pos, nbt, what });
        }
        out
    }
    /// Puts the things of a checkpoint back, those in chunks that are not loaded once they are.
    pub fn revive(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8, s: &Session, t: u32, things: &mut Vec<Thing>) {
        things.retain(|x| {
            if x.dim != dim { return true }
            if !level.is_loaded(host, block_at(x.pos)) { return true }
            let track = match x.what {
                What::Mob { track, .. } => Some(self.newest(s, track)),
                _ => None,
            };
            if let Some(track) = track {
                let over = s.tracks.get(usize::from(track)).is_none_or(|k| k.void || (t > k.end && k.fate != Fate::Open));
                if over || self.dead.contains(&track) || self.live.iter().any(|l| l.track == track) { return false }
            }
            let Some(entity) = summon(host, dim, &x.kind, x.pos, x.nbt.clone()) else { return false };
            match (track, &x.what) {
                (Some(track), What::Mob { free, .. }) => {
                    if !fighter(&x.kind) { pause(host, entity, true) }
                    self.held.insert(entity.id());
                    self.live.push(Live { entity, dim, track, new: false, free: *free, wake: false, lit: false, step: usize::MAX });
                }
                (_, What::Vehicle) => { self.vehicles.insert(entity.id()); }
                _ => {}
            }
            false
        });
    }
    pub fn lost(&self) -> HashSet<u16> {
        self.dead.clone()
    }
    pub fn set_lost(&mut self, dead: HashSet<u16>) {
        self.dead = dead;
    }

    pub fn sweep(&mut self, host: &mut dyn ServerHost, level: LevelRef) -> bool {
        let Some(all) = level.all_entities(host) else { return false };
        for e in all {
            let Some(kind) = e.kind(host).map(|k| k.id(host)) else { continue };
            if kind == "minecraft:player" || kind == DRAGON { continue }
            if loose(&kind) || self.vehicles.remove(&e.id()) || host.mob(e).is_some() { e.discard(host); }
        }
        true
    }

    /// One tick of a level's mobs. `t` is the run's clock, `start` its first tick.
    pub fn tick(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8, s: &mut Session, t: u32, start: u32) {
        self.follow(host, level, dim, s, t);
        if t % 5 == 0 || t < start + 5 { self.bring_back(host, level, dim, s, t) }
        if t % 10 == 1 || t == start { self.meet(host, level, dim, s, t, start) }
    }

    /// The moment before a run, when the clock stands still.
    pub fn idle(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8, s: &Session, t: u32) {
        self.bring_back(host, level, dim, s, t.max(1));
    }

    fn follow(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8, s: &mut Session, t: u32) {
        let (dead, grown, hurt) = (&mut self.dead, &mut self.grown, &self.hurt);
        let bosses = FIGHTERS.map(|f| s.find(f));
        let gone_tracks = &mut self.gone;
        let (held, killer, run) = (&mut self.held, self.killer, s.next_number);
        self.live.retain_mut(|l| {
            if l.dim != dim { return true }
            let Some(k) = s.tracks.get_mut(usize::from(l.track)) else { return false };
            match l.entity.is_alive(host) {
                Some(true) => {}
                gone => {
                    // Out with its chunk it only waits; anything else is the end of it.
                    let here = k.steps.last().is_some_and(|p| level.is_loaded(host, block_at(p.pos.map(f64::from))));
                    held.remove(&l.entity.id());
                    if gone.is_none() && !here { return false }
                    dead.insert(l.track);
                    if l.new {
                        gone_tracks.insert(l.entity.id(), l.track);
                        k.end = t;
                        let slain = hurt.get(&l.track).is_some_and(|h| t.saturating_sub(*h) < 10);
                        k.by = run;
                        k.fate = if k.blast().is_some_and(|b| b + 2 >= t) { Fate::Left } else if slain { Fate::Slain } else if gone.is_some() { Fate::Died } else { Fate::Left };
                        grown.insert(l.track);
                    }
                    return false;
                }
            }
            if std::mem::take(&mut l.wake) {
                if std::mem::take(&mut l.lit) { light(host, l.entity, false) }
                pause(host, l.entity, false);
            }
            if l.free { return true }
            let boss = bosses.contains(&Some(k.kind));
            if !l.new && !boss && t >= k.end && k.fate != Fate::Open {
                // It ends on the very tick it did, however well its killers aim.
                if k.fate == Fate::Left { l.entity.discard(host); } else { finish(host, l.entity, k, killer) }
                held.remove(&l.entity.id());
                dead.insert(l.track);
                return false;
            }
            if !l.new && !l.lit && k.blast().is_some_and(|b| b > t && b <= t + FUSE) {
                l.lit = true;
                light(host, l.entity, true);
            }
            if t % EVERY != 0 { return true }
            if !l.new && t > k.end {
                match k.fate {
                    Fate::Open => {
                        // From here it may despawn like any other, or every run would leave more of them.
                        l.new = true;
                        k.by = run;
                        held.remove(&l.entity.id());
                        pause(host, l.entity, false);
                    }
                    // What killed it the first time wasn't a hit of the player's: a fall, the sun.
                    Fate::Died if t > k.end + 6 => {
                        l.entity.set_invulnerable_time(host, 0);
                        l.entity.hurt(host, "minecraft:generic_kill", 100_000.0, None, None);
                        dead.insert(l.track);
                        return false;
                    }
                    Fate::Left => {
                        l.entity.discard(host);
                        dead.insert(l.track);
                        return false;
                    }
                    // The copy that killed it is gone, or it missed.
                    Fate::Slain if t > k.end + 40 => {
                        l.free = true;
                        held.remove(&l.entity.id());
                        pause(host, l.entity, false);
                    }
                    Fate::Died | Fate::Slain => {}
                }
            }
            if l.new {
                if let (Some(p), Some([yaw, pitch])) = (l.entity.position(host), l.entity.rotation(host)) {
                    let head = l.entity.head_yaw(host).unwrap_or(yaw);
                    k.push(Step { t, pos: p.map(|v| v as f32), yaw: pack_angle(yaw), head: pack_angle(head), pitch: pack_angle(pitch) });
                    k.end = t;
                    grown.insert(l.track);
                }
            } else {
                let i = k.index(t);
                // A mob that stands still costs nothing.
                // Shoved off its place, by the player or a copy's blow, it goes back.
                if let Some(p) = k.steps.get(i)
                    && (i != l.step || l.entity.position(host).is_some_and(|at| dist2(at, p.pos.map(f64::from)) > 0.01))
                {
                    l.entity.teleport_to(host, p.pos.map(f64::from), Some([unpack_angle(p.yaw), unpack_angle(p.pitch)]));
                    l.entity.set_head_yaw(host, unpack_angle(p.head));
                    l.step = i;
                }
            }
            true
        });
    }

    /// Makes the mobs whose time it is, where their chunk is loaded.
    fn bring_back(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8, s: &Session, t: u32) {
        let here: HashSet<u16> = self.live.iter().map(|l| l.track).collect();
        for (i, k) in s.tracks.iter().enumerate() {
            let track = i as u16;
            // A mob has one path in force; the others are what it did before someone interfered.
            if k.void || self.known.get(&k.uuid) != Some(&track) { continue }
            if k.dim != dim || k.start > t || (t > k.end && k.fate != Fate::Open) || here.contains(&track) || self.dead.contains(&track) {
                continue;
            }
            let kind = s.text(k.kind);
            // A wither comes from the copies that build it. (Bodies were taken for mobs before 0.2.1.)
            if kind == WITHER || kind == BODY { continue }
            let step = k.index(t);
            let Some(p) = k.steps.get(step) else { continue };
            let pos = p.pos.map(f64::from);
            if !level.is_loaded(host, block_at(pos)) { continue }
            let Some(Tag::Compound(mut nbt)) = take_nbt(&mut In(&k.nbt), 0) else { continue };
            let angles = [p.yaw, p.pitch].map(|a| Tag::Float(unpack_angle(a).to_bits())).to_vec();
            nbt.insert("Rotation".into(), Tag::List(angles));
            // Recordings before 0.2.1 marked every mob as one to keep.
            if !host.entity_type_is_animal(kind) && !nbt.contains_key(&"CustomName".into()) {
                nbt.remove(&"PersistenceRequired".into());
            }
            let Some(entity) = summon(host, dim, kind, pos, nbt) else {
                self.dead.insert(track);
                continue;
            };
            if !fighter(kind) { pause(host, entity, true) }
            self.held.insert(entity.id());
            self.live.push(Live { entity, dim, track, new: false, free: false, wake: false, lit: false, step });
        }
    }

    /// Starts a track for each mob seen for the first time.
    fn meet(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8, s: &mut Session, t: u32, start: u32) {
        let Some(all) = level.all_entities(host) else { return };
        let here: HashSet<u32> = self.live.iter().map(|l| l.entity.id()).collect();
        for e in all {
            if here.contains(&e.id()) || host.mob(e).is_none() || e.is_alive(host) != Some(true) { continue }
            let Some(kind) = e.kind(host).map(|k| k.id(host)) else { continue };
            if kind == DRAGON || kind == BODY { continue }
            let (Some(uuid), Some(pos)) = (e.uuid(host), e.position(host)) else { continue };
            if self.known.contains_key(&uuid) { continue }
            let kind_i = s.intern(&kind);
            if kind == WITHER {
                let taken: Vec<u16> = self.live.iter().map(|l| l.track).collect();
                if let Some(track) = s.match_track(kind_i, dim, pos, t, &taken) {
                    self.live.push(Live { entity: e, dim, track, new: false, free: false, wake: false, lit: false, step: usize::MAX });
                    continue;
                }
            }
            if s.tracks.len() >= usize::from(NO_TRACK) { return }
            let mut nbt = e.nbt(host).unwrap_or_default();
            for key in ["Passengers", "leash", "Motion", "Pos", "id"] { nbt.remove(&key.into()); }
            let mut o = Out::default();
            put_nbt(&mut o, &Tag::Compound(nbt));
            let [yaw, pitch] = e.rotation(host).unwrap_or_default();
            // Those met in the first moments were there all along.
            let from = if t < start + 12 { start } else { t };
            let step = Step { t: from, pos: pos.map(|v| v as f32), yaw: pack_angle(yaw), head: pack_angle(yaw), pitch: pack_angle(pitch) };
            let track = s.tracks.len() as u16;
            s.tracks.push(Track { kind: kind_i, uuid, dim, start: from, end: t, nbt: o.0, steps: vec![step], by: s.next_number, exact: true, ..Track::default() });
            self.known.insert(uuid, track);
            self.grown.insert(track);
            self.live.push(Live { entity: e, dim, track, new: true, free: false, wake: false, lit: false, step: 0 });
        }
    }
}

/// Whether the mob spawning belongs in this run. Where an earlier run already was at this moment, its mobs are
/// known: another one would make every run fuller than the last.
pub fn spawn_allowed(s: &Session, dim: u8, pos: [f64; 3], t: u32, player: Option<[f64; 3]>) -> bool {
    // This close to the player nothing spawns by itself: an egg, a calf, a spawner.
    if player.is_some_and(|p| dist2(p, pos) < 24.0 * 24.0) { return true }
    !watched(s, dim, pos, t)
}
/// Whether an earlier run had this place loaded at this moment.
pub fn watched(s: &Session, dim: u8, pos: [f64; 3], t: u32) -> bool {
    s.echoes.iter().filter_map(|e| e.frame(t)).any(|f| {
        let d = [f64::from(f.pos[0]) - pos[0], f64::from(f.pos[2]) - pos[2]];
        f.dim == dim && d[0] * d[0] + d[1] * d[1] < 128.0 * 128.0
    })
}

/// A dimension's number from its level.
pub fn dim_at(host: &dyn Host, level: LevelRef) -> Option<u8> {
    dim_named(&level.dimension().id(host)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_checkpoint_is_gone_back_to_without_the_beginning() {
        let at = |x: i32| Change { dim: 0, pos: [x, 64, 0], old: 0u8, data: None };
        let mut u = Undo::<u8>::default();
        u.note(at(1));
        u.late = Some(Box::default());
        u.note(Change { old: 7, ..at(1) });
        u.note(Change { old: 5, ..at(40) });
        assert!(u.knows(0, [1, 64, 0]) && !u.knows(0, [2, 64, 0]));
        u.turn_back();
        assert!(u.due.is_empty() && u.waits((0, 0, 0)) && u.waits((0, 2, 0)));
        let late = u.late.take().unwrap();
        assert_eq!(late.base[&(0, 0, 0)][&[1, 64, 0]].0, 7, "as it was at the checkpoint");
        // The beginning is still known, for when it is asked for.
        u.turn_back();
        assert_eq!((u.base[&(0, 0, 0)][&[1, 64, 0]].0, u.due.len()), (0, 2));
    }
    #[test]
    fn only_something_new_takes_a_mob_off_its_path() {
        let k = Track { hurts: vec![100], ..Track::default() };
        assert_eq!(judge(&k, "minecraft:player_attack", true, false, 105), Blow::New);
        assert_eq!(judge(&k, "minecraft:lava", false, false, 110), Blow::Shown, "it burnt then the first time too");
        assert_eq!(judge(&k, "minecraft:lava", false, false, 300), Blow::New, "someone put it there");
        assert_eq!(judge(&k, "minecraft:in_wall", false, false, 300), Blow::Spared);
        assert_eq!(judge(&k, "minecraft:arrow", false, true, 300), Blow::Shown);
    }
    #[test]
fn a_block_goes_back_to_what_it_was_first() {
        let at = |old| Change { dim: 0, pos: [3, 64, -5], old, data: None };
        let key = (0, 0, -1);
        let mut u = Undo::<&str>::default();
        u.note(at("stone"));
        u.note(at("air"));
        assert!(!u.waits(key));
        u.turn_back();
        assert!(u.waits(key));
        assert_eq!(u.base[&key][&[3, 64, -5]].0, "stone");
        // The next run changes it again, from there, and it goes back again.
        u.due.clear();
        u.turn_back();
        assert!(!u.waits(key), "nothing changed since");
        u.note(at("stone"));
        u.turn_back();
        assert!(u.waits(key));
        assert_eq!(u.unsaved.len(), 1, "and is in the file once");
    }

    #[test]
    fn mobs_only_spawn_where_no_run_has_been_at_that_moment() {
        let mut s = Session::new(0);
        let frame = |x| Frame { pos: [x, 64.0, 0.0], yaw: 0, pitch: 0, pose: 0, dim: 0 };
        let mut e = Echo { number: 1, start: 1, ..Echo::default() };
        e.push_frame(1, frame(0.0));
        e.push_frame(50, frame(0.0));
        s.echoes.push(e);
        let far = Some([5000.0, 64.0, 0.0]);
        assert!(!spawn_allowed(&s, 0, [60.0, 64.0, 0.0], 30, far), "known ground");
        assert!(spawn_allowed(&s, 0, [60.0, 64.0, 0.0], 51, far), "after that run ended");
        assert!(spawn_allowed(&s, 0, [400.0, 64.0, 0.0], 30, far), "nobody was there");
        assert!(spawn_allowed(&s, 1, [60.0, 64.0, 0.0], 30, far), "another dimension");
        assert!(spawn_allowed(&s, 0, [60.0, 64.0, 0.0], 30, Some([55.0, 64.0, 0.0])), "the player's own egg");
    }

    #[test]
    fn a_run_thrown_away_leaves_the_mobs_as_they_were() {
        let step = |t| Step { t, pos: [t as f32, 0.0, 0.0], yaw: 0, head: 0, pitch: 0 };
        let mut s = Session::new(0);
        s.tracks.push(Track { uuid: 1, end: 5, steps: vec![step(1)], ..Track::default() });
        let mut m = Mobs::default();
        m.learn(&s);
        m.mark(&s);
        s.tracks[0].push(step(9));
        s.tracks[0].end = 9;
        s.tracks[0].fate = Fate::Died;
        s.tracks.push(Track { uuid: 2, ..Track::default() });
        m.grown.extend([0, 1]);
        m.forget_run(&mut s);
        assert_eq!((s.tracks.len(), s.tracks[0].steps.len(), s.tracks[0].end, s.tracks[0].fate), (1, 1, 5, Fate::Open));
        assert!(m.knows(1) && !m.knows(2) && m.grown.is_empty());
    }
}
