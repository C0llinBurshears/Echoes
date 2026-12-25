//! The loop itself: recording the player, starting the world over, and acting out the earlier runs.
use crate::claims::{Claims, ENDER, Spot};
use crate::fire::Fires;
use crate::model::*;
use crate::world::*;
use mod_api::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;

pub const COMMANDS: [&str; 13] = [
    "echo",
    "echo start",
    "echo stop",
    "echo end",
    "echo discard",
    "echo undo",
    "echo hide",
    "echo list",
    "echo checkpoint",
    "echo checkpoint <name:word>",
    "echo goto <name:word>",
    "echo delete <number:integer(1,1000000)>",
    "echo delete everything",
];
/// How far from where it lay a picked up item is looked for, and for how many ticks: drops never
/// bounce the same way twice.
const REACH: f64 = 4.0;
const PATIENCE: u32 = 30;
const FIRE: &str = "minecraft:fire";
/// How many ticks ahead a copy's coming for its things is looked for.
const SAVED: u32 = 200;
const BAR: &str = "echoes:timer";
const TAG: &str = "echoes_copy";
/// The bar fills up over ten minutes, the video's limit. Nothing ends when it is full.
const LIMIT: u32 = 12_000;
/// Ticks ahead that chunks are asked for.
const AHEAD: u32 = 120;
/// A copy this close is not drawn: it stands inside the player and would take every click.
const NEAR: f64 = 1.2;
const POSES: [Pose; 6] = [
    Pose::Standing, Pose::Crouching, Pose::Swimming, Pose::FallFlying, Pose::Sleeping, Pose::SpinAttack,
];
const SLOTS: [EquipmentSlot; 6] = [
    EquipmentSlot::MainHand, EquipmentSlot::OffHand, EquipmentSlot::Feet,
    EquipmentSlot::Legs, EquipmentSlot::Chest, EquipmentSlot::Head,
];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    /// No loop in this world, or it is paused.
    #[default]
    Off,
    /// Putting the world back and the player at the start; counts the ticks both have been ready.
    Reset { there: u32 },
    /// Running the earlier runs up to the checkpoint at full speed.
    Forward { stuck: u32 },
    Play { moving: bool },
}

/// The body of a copy in the world.
struct Body {
    entity: EntityRef,
    dim: u8,
    last: Option<Frame>,
}

/// What is replayed of one earlier run.
#[derive(Default)]
struct Actor {
    next: usize,
    gear: [u32; 6],
    dirty: bool,
    swing: bool,
    body: Option<Body>,
}

impl Actor {
    /// Where the copy of `echo` stands at tick `t`.
    fn at(echo: &Echo, t: u32) -> Self {
        let mut a = Self { next: echo.events.partition_point(|(at, _)| *at <= t), dirty: true, ..Self::default() };
        for (_, e) in &echo.events[..a.next] {
            if let Event::Equip { slot, item } = e { a.gear[usize::from(*slot).min(5)] = *item }
        }
        a
    }
}

struct Pending {
    entity: u32,
    kind: String,
    amount: f32,
    tick: u32,
}

/// Everything as it was at the checkpoint runs start from, next to what `Undo::late` holds: with it a run starts
/// there at once. Without it, as after the game was closed, all that led up to it is played again first.
struct Moment {
    name: String,
    t: u32,
    /// The run it was set in the middle of; 0 when it was taken before one.
    run: u32,
    claims: Claims<ItemStack>,
    fires: HashMap<Spot, u32>,
    queues: [VecDeque<(u32, Event)>; 3],
    sticky: HashSet<(u8, i32, i32)>,
    picks: Vec<(u32, u8, [f64; 3], ItemStack)>,
    lost: HashSet<u16>,
    ender: Vec<(u32, ItemStack)>,
    things: Vec<Thing>,
    /// The levels still to be looked at, each in its own tick.
    look: [bool; 3],
}

#[derive(Default)]
pub struct State {
    moment: Option<Moment>,
    /// The checkpoint's things that are still to be put back.
    things: Vec<Thing>,
    pub tickets: Option<TicketController>,
    phase: Phase,
    /// Ticks the phase has lasted.
    waited: u32,
    /// The run's clock: the tick being played.
    t: u32,
    target: u32,
    owner: Option<PlayerRef>,
    session: Option<Session>,
    path: PathBuf,
    run: Echo,
    actors: Vec<Actor>,
    /// What is to be done in each dimension, with the run that did it or saw it.
    queues: [VecDeque<(u32, Event)>; 3],
    fires: Fires,
    claims: Claims<ItemStack>,
    /// What the player's own doing dropped, which copies leave alone.
    mine: HashSet<u32>,
    chunks: HashSet<(u8, i32, i32)>,
    sticky: HashSet<(u8, i32, i32)>,
    states: HashMap<u32, Option<BlockState>>,
    hidden: bool,
    /// The levels that still hold the last run's mobs and items.
    stale: [bool; 3],
    ticks: u32,
    undo: Undo,
    pub mobs: Mobs,
    ended: bool,
    bar: Option<BossBarRef>,
    hits: Vec<Pending>,
    gear: [Option<ItemStack>; 6],
    menu: Option<(MenuRef, Vec<Slot>)>,
    pockets: Vec<ItemStack>,
    tossed: Vec<ItemStack>,
    /// When, where, the track of the mob behind it if there is one, what.
    drops: Vec<(u32, u8, Option<u16>, ItemDrop)>,
    /// The blast going off: its tick, the track of the mob that did it, and the blocks it takes.
    blast: Option<(u32, Option<u16>, HashSet<[i32; 3]>)>,
    /// Every blast the recordings hold.
    blasts: Vec<(u32, u8, [f64; 3])>,
    /// What the mobs did to the world, in order: when, which track and which of its deeds.
    deeds: Vec<(u32, u16, usize)>,
    next_deed: usize,
    /// Shots made again by copies and for mobs.
    replayed: HashSet<u32>,
    anchor: [f64; 3],
    /// Items copies are still bending down for: until when, where, what.
    picks: Vec<(u32, u8, [f64; 3], ItemStack)>,
}

pub fn dim_of(d: impl std::fmt::Debug + PartialEq + Copy) -> Option<u8> {
    // The engine's `Dimension` is not named by the API; its own names are stable.
    match format!("{d:?}").as_str() {
        "Overworld" => Some(0),
        "Nether" => Some(1),
        "End" => Some(2),
        _ => None,
    }
}
/// A dimension's number from its name.
pub fn dim_named(id: &str) -> Option<u8> {
    dim_index(id)
}
fn say(host: &mut dyn ServerHost, to: PlayerRef, line: impl Into<String>) {
    let _ = to.tell(host, Text::literal(format!("[Echoes] {}", line.into())));
}
fn tag_string(s: &str) -> Tag {
    Tag::String(s.into())
}
fn doubles(v: [f64; 3]) -> Tag {
    Tag::List(v.map(|v| Tag::Double(v.to_bits())).to_vec())
}
fn name_of(state: &str) -> &str {
    state.split('[').next().unwrap_or(state)
}

/// NBT in the mod's own file: a kind byte and the value, compounds and lists with a count.
pub fn put_nbt(o: &mut Out, t: &Tag) {
    match t {
        Tag::End => o.u8(0),
        Tag::Byte(v) => { o.u8(1); o.u8(*v as u8); }
        Tag::Short(v) => { o.u8(2); o.i16(*v); }
        Tag::Int(v) => { o.u8(3); o.i32(*v); }
        Tag::Long(v) => { o.u8(4); o.i64(*v); }
        Tag::Float(v) => { o.u8(5); o.u32(*v); }
        Tag::Double(v) => { o.u8(6); o.u64(*v); }
        Tag::ByteArray(v) => { o.u8(7); o.u32(v.len() as u32); v.iter().for_each(|b| o.u8(*b as u8)); }
        Tag::String(v) => { o.u8(8); o.str(&v.to_string().unwrap_or_default()); }
        Tag::List(v) => { o.u8(9); o.u32(v.len() as u32); v.iter().for_each(|t| put_nbt(o, t)); }
        Tag::Compound(v) => {
            o.u8(10);
            o.u32(v.len() as u32);
            for (k, t) in v { o.str(&k.to_string().unwrap_or_default()); put_nbt(o, t); }
        }
        Tag::IntArray(v) => { o.u8(11); o.u32(v.len() as u32); v.iter().for_each(|n| o.i32(*n)); }
        Tag::LongArray(v) => { o.u8(12); o.u32(v.len() as u32); v.iter().for_each(|n| o.i64(*n)); }
    }
}
pub fn take_nbt(i: &mut In, depth: u32) -> Option<Tag> {
    if depth > 64 { return None }
    Some(match i.u8()? {
        0 => Tag::End,
        1 => Tag::Byte(i.u8()? as i8),
        2 => Tag::Short(i.i16()?),
        3 => Tag::Int(i.i32()?),
        4 => Tag::Long(i.i64()?),
        5 => Tag::Float(i.u32()?),
        6 => Tag::Double(i.u64()?),
        7 => { let n = i.u32()?; Tag::ByteArray((0..n).map(|_| i.u8().map(|b| b as _)).collect::<Option<_>>()?) }
        8 => Tag::String(i.str()?.as_str().into()),
        9 => { let n = i.u32()?; Tag::List((0..n).map(|_| take_nbt(i, depth + 1)).collect::<Option<_>>()?) }
        10 => {
            let n = i.u32()?;
            Tag::Compound((0..n).map(|_| Some((i.str()?.as_str().into(), take_nbt(i, depth + 1)?))).collect::<Option<_>>()?)
        }
        11 => { let n = i.u32()?; Tag::IntArray((0..n).map(|_| i.i32()).collect::<Option<_>>()?) }
        12 => { let n = i.u32()?; Tag::LongArray((0..n).map(|_| i.i64()).collect::<Option<_>>()?) }
        _ => return None,
    })
}

// ---- recording

impl State {
    pub fn playing(&self) -> bool {
        matches!(self.phase, Phase::Play { .. }) && !self.ended
    }
    pub fn is_owner(&self, uuid: u128) -> bool {
        self.owner.is_some_and(|p| p.uuid() == uuid)
    }
    /// Whether the run's clock runs. Unlike `playing`, the rest of the tick the player dies in counts: the creeper
    /// that killed them has yet to break its blocks.
    pub fn watching(&self) -> bool {
        self.phase == (Phase::Play { moving: true })
    }
    fn go(&mut self, phase: Phase) {
        self.phase = phase;
        self.waited = 0;
    }

    /// Stamps an event with the tick it belongs to. The first thing the player does starts the clock.
    pub fn record_event(&mut self, event: Event) {
        if self.phase == (Phase::Play { moving: false }) {
            self.phase = Phase::Play { moving: true };
        }
        // What the player leaves lying or running somewhere is looked after for the rest of the run.
        if matches!(event, Event::Item { .. } | Event::Put { .. } | Event::Block { .. })
            && let Some((d, p)) = event.place()
        {
            self.sticky.insert(chunk_of(d, p));
        }
        let t = self.t.max(self.run.start);
        self.run.events.push((t, event));
    }
    /// The number of the run being played.
    fn number(&self) -> u32 {
        self.session.as_ref().map_or(1, |s| s.next_number)
    }
    fn text(&mut self, s: &str) -> u32 {
        self.session.as_mut().map_or(0, |x| x.intern(s))
    }
    fn item(&mut self, host: &dyn Host, stack: &ItemStack) -> Option<u32> {
        let s = host.item_to_snbt(stack)?;
        Some(self.text(&s))
    }

    pub fn record_block(&mut self, dim: impl std::fmt::Debug + PartialEq + Copy, pos: [i32; 3], state: &str) {
        let Some(dim) = dim_of(dim) else { return };
        let (t, number) = (self.t.max(self.run.start), self.number());
        for pos in self.fires.stir((dim, pos), t, number) { self.record_event(Event::Free { dim, pos }) }
        if name_of(state) == FIRE { self.fires.take((dim, pos), number) }
        self.claims.claim((dim, pos), number);
        let state = self.text(state);
        self.record_event(Event::Block { dim, pos, state });
    }

    /// A fire's tick: how long it is to wait for its next one instead; none to let it burn.
    pub fn fire_tick(&mut self, dim: impl std::fmt::Debug + PartialEq + Copy, pos: [i32; 3]) -> Option<i32> {
        if self.phase == Phase::Off { return None }
        // It has to wait for the clock.
        if !self.watching() { return Some(20) }
        self.fires.tick((dim_of(dim)?, pos), self.t)
    }
    /// Whether lava may light a fire: not where an earlier run already saw what it lit, unless there is something new.
    pub fn lava_lights(&mut self, dim: impl std::fmt::Debug + PartialEq + Copy, pos: [i32; 3]) -> bool {
        if self.phase == Phase::Off { return true }
        let (Some(s), Some(dim)) = (&self.session, dim_of(dim)) else { return true };
        if !self.watching() || (watched(s, dim, pos.map(f64::from), self.t) && !self.fires.worked_near((dim, pos))) { return false }
        self.fires.lava((dim, pos), self.t);
        true
    }
    pub fn record_burn(&mut self, dim: impl std::fmt::Debug + PartialEq + Copy, pos: [i32; 3], old: &str, new: &str) {
        let Some(dim) = dim_of(dim) else { return };
        // Growing older is no news.
        if name_of(old) == name_of(new) { return }
        let number = self.number();
        self.claims.claim((dim, pos), number);
        let from = self.fires.cause((dim, pos), self.t);
        if name_of(new) == FIRE { self.fires.take((dim, pos), number) }
        let (old, new) = (self.text(old), self.text(new));
        self.record_event(Event::Burn { dim, pos, from, old, new });
    }

    /// What mobs and blasts did to the world: a replayed mob doesn't do it again itself.
    /// `mob` is the one that did it, none for a blast.
    pub fn record_ruin(&mut self, dim: impl std::fmt::Debug + PartialEq + Copy, pos: [i32; 3], state: &str, mob: Option<u128>) {
        let Some(dim) = dim_of(dim) else { return };
        let by = match (mob, &self.session) {
            (Some(uuid), Some(s)) => self.mobs.author_by_uuid(s, uuid),
            _ => self.blast.as_ref().filter(|b| b.0 == self.t).and_then(|b| b.1),
        };
        self.claims.claim((dim, pos), self.number());
        let state = self.text(state);
        self.record_deed(by, Event::Block { dim, pos, state });
    }
    /// Writes down what a mob did: with the mob, so that it doesn't happen in a run where the mob went another way.
    fn record_deed(&mut self, by: Option<u16>, event: Event) {
        let t = self.t.max(self.run.start);
        match (by, &mut self.session) {
            (Some(track), Some(s)) => self.mobs.deed(s, track, t, event),
            _ => self.record_event(event),
        }
    }

    /// An explosion is about to happen; true when it must not, since a recording holds it.
    pub fn exploding(&mut self, host: &mut dyn ServerHost, e: &ExplosionStart) -> bool {
        self.blast = None;
        let kind = e.source.and_then(|id| host.entity(id)).and_then(|s| s.kind(host)).map(|k| k.id(host)).unwrap_or_default();
        // These go off again by themselves.
        if ["wither", "crystal", "wind_charge"].iter().any(|k| kind.contains(k)) || e.interaction == BlockInteraction::TriggerBlock { return false }
        let Some(dim) = dim_index(e.dimension) else { return false };
        if e.source.is_some_and(|id| self.replayed.contains(&id))
            || self.blasts.iter().any(|(t, d, p)| *d == dim && t.abs_diff(self.t) <= 10 && dist2(*p, e.center) < 9.0)
        {
            return true;
        }
        let by = e.source.zip(self.session.as_ref()).and_then(|(id, s)| self.mobs.author(s, id));
        self.record_deed(by, Event::Blast { dim, pos: e.center, radius: e.radius });
        self.blast = Some((self.t, by, HashSet::new()));
        false
    }
    pub fn blast_takes(&mut self, blocks: &[[i32; 3]]) {
        if let Some(b) = &mut self.blast { b.2.extend(blocks) }
    }
    /// The drops of a block nobody broke, if the blast did.
    pub fn record_debris(&mut self, dim: impl std::fmt::Debug + PartialEq + Copy, pos: [i32; 3], drops: &[ItemDrop]) {
        if let Some((t, by, cells)) = &self.blast
            && *t == self.t && cells.contains(&pos)
        {
            let by = *by;
            self.record_drops(dim, drops, by);
        }
    }
    /// What dead mobs dropped goes with their tracks.
    fn record_loot(&mut self, host: &mut dyn ServerHost) {
        let all = LOOT.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default();
        if !self.watching() { return }
        for (id, loot) in all {
            let Some(s) = &mut self.session else { return };
            let Some(track) = self.mobs.author(s, id) else { continue };
            let Some(k) = s.tracks.get_mut(usize::from(track)) else { continue };
            let (t, dim) = (self.t, k.dim);
            match loot {
                Loot::Items(drops) => {
                    k.loot = true;
                    self.drops.extend(drops.into_iter().map(|d| (t, dim, Some(track), d)));
                }
                Loot::Xp(amount) => {
                    let last = k.steps.last().map(|p| p.pos.map(f64::from)).unwrap_or_default();
                    let pos = host.entity(id).and_then(|e| e.position(host)).unwrap_or(last);
                    self.mobs.deed(s, track, t, Event::Xp { dim, pos, amount });
                }
            }
        }
    }
    fn flush_drops(&mut self, host: &dyn Host) {
        for (t, dim, by, d) in std::mem::take(&mut self.drops) {
            let Some(item) = self.item(host, &d.stack) else { continue };
            let e = Event::Item { dim, pos: d.position, vel: d.velocity, delay: d.pickup_delay, item };
            match (by, &mut self.session) {
                (Some(track), Some(s)) => self.mobs.deed(s, track, t, e),
                _ => self.run.events.push((t, e)),
            }
        }
    }

    /// Something is about to hurt a mob. False when it must not, and the damage may be taken out of it.
    pub fn blow(&mut self, id: u32, source: &HurtSource, damage: &mut DamageContainer) -> bool {
        if !matches!(self.phase, Phase::Play { .. }) { return true }
        let Some(s) = &mut self.session else { return true };
        let mine = self.owner.is_some_and(|p| p.entity().id() as i32 == source.causing);
        let t = self.t.max(self.run.start);
        match self.mobs.blow(s, id, source.damage_type, mine, self.replayed.contains(&(source.direct as u32)), t) {
            Blow::Real => {}
            Blow::Shown => damage.set_new_damage(0.0),
            Blow::Spared => return false,
            Blow::New if mine || self.phase == (Phase::Play { moving: true }) => self.mobs.divert(s, id, t),
            Blow::New => return false,
        }
        true
    }

    /// The hook that tells of drops has no item codec, so they wait for the player's own tick.
    pub fn record_drops(&mut self, dim: impl std::fmt::Debug + PartialEq + Copy, drops: &[ItemDrop], by: Option<u16>) {
        let Some(dim) = dim_of(dim) else { return };
        let t = self.t.max(self.run.start);
        self.drops.extend(drops.iter().map(|d| (t, dim, by, d.clone())));
    }

    pub fn record_toss(&mut self, host: &mut dyn ServerHost, item: ItemEntityRef) {
        let Some(stack) = item.stack(host) else { return };
        let Some(me) = self.owner else { return };
        let Some(dim) = me.dimension(host).and_then(|d| dim_index(&d.to_string())) else { return };
        let eyes = me.entity().eye_position(host).unwrap_or_default();
        let look = me.entity().view_vector(host).unwrap_or_default();
        let pos = item.entity().position(host).filter(|p| *p != [0.0; 3]).unwrap_or([eyes[0], eyes[1] - 0.3, eyes[2]]);
        let vel = item.entity().velocity(host).filter(|v| *v != [0.0; 3])
            .unwrap_or([look[0] * 0.3, look[1] * 0.3 + 0.1, look[2] * 0.3]);
        let Some(id) = self.item(host, &stack) else { return };
        self.tossed.push(stack);
        self.record_event(Event::Item { dim, pos, vel, delay: 20, item: id });
    }

    pub fn record_pickup(&mut self, host: &mut dyn ServerHost, at: Option<[f64; 3]>, original: &ItemStack, left: Option<&ItemStack>) {
        let Some(me) = self.owner else { return };
        let taken = original.count().saturating_sub(left.map_or(0, ItemStack::count));
        let Some(dim) = me.dimension(host).and_then(|d| dim_index(&d.to_string())) else { return };
        let Some(pos) = at.or_else(|| me.entity().position(host)) else { return };
        let mut stack = original.clone();
        if taken == 0 || stack.set_count(taken).is_err() { return }
        let Some(item) = self.item(host, &stack) else { return };
        self.record_event(Event::Pick { dim, pos, item });
    }

    /// What the player carried falls where they died, as it would have: from here on their copy drops it.
    fn record_death(&mut self, host: &mut dyn ServerHost, player: PlayerRef) {
        let keep = player.level(host).and_then(|l| l.game_rule(host, "minecraft:keep_inventory").ok().flatten());
        if matches!(keep, Some(GameRuleValue::Bool(true))) { return }
        let Some(dim) = player.dimension(host).and_then(|d| dim_index(&d.to_string())) else { return };
        let me = player.entity();
        let Some(pos) = me.eye_position(host).or_else(|| me.position(host)) else { return };
        let mut stacks: Vec<ItemStack> = player.inventory_slots(host).unwrap_or_default().into_iter().map(|(_, s)| s).collect();
        stacks.extend(player.container_menu(host).and_then(|m| m.carried(host)).flatten());
        for (i, stack) in stacks.iter().enumerate() {
            let Some(item) = self.item(host, stack) else { continue };
            self.record_event(Event::Item { dim, pos: [pos[0], pos[1] - 0.3, pos[2]], vel: scatter(self.t, i as u32), delay: 40, item });
        }
    }

    pub fn record_hit(&mut self, entity: i32, kind: &str, causing: i32, amount: f32) {
        let me = self.owner.map(|p| p.entity().id() as i32);
        if me == Some(entity) || amount <= 0.0 || kind == "minecraft:mannequin" { return }
        let t = self.t.max(self.run.start);
        if me != Some(causing) {
            if let Some(s) = &mut self.session { self.mobs.hurt_by_world(s, entity as u32, t) }
            return;
        }
        if let Some(track) = self.mobs.track_of(entity as u32) { self.mobs.struck(track, t) }
        // Where it stood is read on the player's tick: this hook has no entity reads.
        self.hits.push(Pending { entity: entity as u32, kind: kind.into(), amount, tick: self.t.max(self.run.start) });
    }

    pub fn record_shot(&mut self, host: &mut dyn ServerHost, entity: u32, kind: &str, mine: bool) {
        if kind == "minecraft:fishing_bobber" { return }
        // A mob's shot is kept too, damage and all, since replayed mobs don't shoot; one that still does is a boss.
        let theirs = matches!(kind, "minecraft:arrow" | "minecraft:spectral_arrow" | "minecraft:small_fireball" | "minecraft:fireball" | "minecraft:splash_potion");
        if !mine && (!theirs || self.phase != (Phase::Play { moving: true })) { return }
        let Some(e) = host.entity(entity) else { return };
        let (Some(pos), Some(vel)) = (e.position(host), e.velocity(host)) else { return };
        let Some(dim) = self.owner.and_then(|p| p.dimension(host)).and_then(|d| dim_index(&d.to_string())) else { return };
        let mut nbt = e.nbt(host).unwrap_or_default();
        let by = match (nbt.get(&"Owner".into()), &self.session) {
            (Some(Tag::IntArray(v)), Some(s)) if !mine => self.mobs.author_by_uuid(s, v.iter().fold(0u128, |a, n| a << 32 | u128::from(*n as u32))),
            _ => None,
        };
        // Nobody's: a copy's pearl must not move the player, and its arrow's damage is a hit of its own.
        for key in ["UUID", "Owner", "Pos", "Motion", "id", "LeftOwner", "HasBeenShot"] {
            nbt.remove(&key.into());
        }
        if nbt.contains_key(&"damage".into()) {
            if mine { nbt.insert("damage".into(), Tag::Double(0f64.to_bits())); }
            nbt.insert("pickup".into(), Tag::Byte(0));
        }
        let mut o = Out::default();
        put_nbt(&mut o, &Tag::Compound(nbt));
        let kind = self.text(kind);
        self.record_deed(by, Event::Shoot { dim, kind, pos, vel, nbt: o.0 });
    }

    /// Whether an entity may join: `from_disk` for one that comes with its chunk.
    pub fn may_join(&mut self, host: &mut dyn ServerHost, dim: &str, id: u32, kind: &str, pos: [f64; 3], from_disk: bool) -> bool {
        if self.phase == Phase::Off || kind == DRAGON || kind == WITHER { return true }
        let (Some(s), Some(dim)) = (&self.session, dim_index(dim)) else { return true };
        let playing = matches!(self.phase, Phase::Play { moving: true });
        if !from_disk && ["boat", "raft", "minecart"].iter().any(|k| kind.ends_with(k)) {
            self.mobs.vehicles.insert(id);
            return true;
        }
        if from_disk && matches!(kind, "minecraft:item" | "minecraft:experience_orb" | "minecraft:arrow" | "minecraft:mannequin") {
            // Left in an unloaded chunk by a run that is over.
            return false;
        }
        // The drops are announced right before they appear.
        if playing && kind == "minecraft:item" && self.just_dropped(pos) { self.mine.insert(id); }
        let Some(e) = host.entity(id) else { return true };
        if host.mob(e).is_none() { return true }
        if from_disk {
            // One that is known comes from its track instead.
            return !e.uuid(host).is_some_and(|u| self.mobs.knows(u));
        }
        if !playing { return s.tracks.is_empty() }
        let player = self.owner.and_then(|p| p.entity().position(host));
        spawn_allowed(s, dim, pos, self.t, player)
    }
    /// Whether something the player broke or killed this tick drops its things here.
    fn just_dropped(&self, pos: [f64; 3]) -> bool {
        let near = |d: &ItemDrop| dist2(d.position, pos) < 0.25;
        self.drops.iter().any(|(t, _, _, d)| *t == self.t.max(self.run.start) && near(d))
            || LOOT.lock().is_ok_and(|l| l.iter().any(|(_, l)| matches!(l, Loot::Items(all) if all.iter().any(near))))
    }
    /// Whether the level may look for a new mob here at all; saves making one only to refuse it.
    pub fn may_spawn(&self, host: &dyn Host, dim: &str, pos: [f64; 3]) -> bool {
        let (Some(s), Some(dim)) = (&self.session, dim_index(dim)) else { return true };
        match self.phase {
            Phase::Off => true,
            Phase::Play { moving: true } => spawn_allowed(s, dim, pos, self.t, self.owner.and_then(|p| p.entity().position(host))),
            _ => s.tracks.is_empty(),
        }
    }
    /// The player hit or used a mob.
    pub fn touched(&mut self, id: u32) {
        let t = self.t.max(self.run.start);
        if let Some(s) = &mut self.session { self.mobs.divert(s, id, t) }
    }
    /// Remembers what a container held, before anyone changes it.
    pub fn note_box(&mut self, host: &dyn Host, level: LevelRef, dim: u8, pos: [i32; 3]) {
        let around = [[0, 0], [1, 0], [-1, 0], [0, 1], [0, -1]];
        for [dx, dz] in around {
            let at = [pos[0] + dx, pos[1], pos[2] + dz];
            if self.undo.knows(dim, at) { continue }
            let (Some(old), Some(b)) = (level.block_state(host, at), host.block_entity(level, at)) else { continue };
            // Beside it only the other half of a double chest matters.
            if [dx, dz] != [0, 0] && !host.block_state_string(old).is_some_and(|n| name_of(&n).ends_with("chest")) { continue }
            if let Some(data) = b.data(host) { self.undo.note(Change { dim, pos: at, old, data: Some(data) }) }
        }
    }

    /// The end of the player's own tick: where they are and what they hold.
    pub fn record_player(&mut self, host: &mut dyn ServerHost, player: PlayerRef) {
        if self.owner != Some(player) { return }
        let me = player.entity();
        let (Some(pos), Some([yaw, pitch])) = (me.position(host), me.rotation(host)) else { return };
        if self.phase == (Phase::Play { moving: false }) {
            let [x, y, z] = self.anchor;
            if (pos[0] - x).abs() > 0.02 || (pos[2] - z).abs() > 0.02 || pos[1] - y > 0.2 {
                self.phase = Phase::Play { moving: true };
            }
        }
        let late = !self.drops.is_empty() || !self.hits.is_empty();
        self.flush_drops(host);
        self.record_hits(host, me, pos);
        // Hits and drops are written a moment late; the replay reads the list in order.
        if late { self.run.events.sort_by_key(|(t, _)| *t) }
        self.record_gear(host, me);
        if self.phase != (Phase::Play { moving: true }) || self.t < self.run.start { return }
        let Some(dim) = player.dimension(host).and_then(|d| dim_index(&d.to_string())) else { return };
        let pose = match me.pose(host).unwrap_or("standing") {
            "crouching" => 1,
            "swimming" => 2,
            "sleeping" => 4,
            "spin_attack" => 5,
            p if p.starts_with("fall") => 3,
            _ => 0,
        };
        self.run.push_frame(self.t, Frame {
            pos: pos.map(|v| v as f32), yaw: pack_angle(yaw), pitch: pack_angle(pitch), pose, dim,
        });
    }

    fn record_hits(&mut self, host: &mut dyn ServerHost, me: EntityRef, my_pos: [f64; 3]) {
        for h in std::mem::take(&mut self.hits) {
            let at = host.entity(h.entity).and_then(|e| e.position(host)).unwrap_or_else(|| {
                // It is gone already: about where the player was looking.
                let v = me.view_vector(host).unwrap_or_default();
                std::array::from_fn(|i| my_pos[i] + v[i] * 2.5)
            });
            let Some(dim) = me.level(host).and_then(|l| l.dimension().id(host)).and_then(|d| dim_index(&d)) else { continue };
            let track = self.mobs.track_of(h.entity).unwrap_or(NO_TRACK);
            let kind = self.text(&h.kind);
            self.record_event(Event::Hit { dim, kind, pos: at, amount: h.amount, track });
            if let Some(last) = self.run.events.last_mut() { last.0 = h.tick }
        }
    }

    fn record_gear(&mut self, host: &mut dyn ServerHost, me: EntityRef) {
        let Some(body) = host.living(me) else { return };
        for (i, slot) in SLOTS.into_iter().enumerate() {
            let now = body.equipment(host, slot);
            let same = match (&now, &self.gear[i]) {
                (None, None) => true,
                (Some(a), Some(b)) => a.same_item(b),
                _ => false,
            };
            if same { continue }
            let item = match &now { Some(s) => self.item(host, s).unwrap_or(0), None => 0 };
            self.gear[i] = now;
            let t = self.t.max(self.run.start);
            self.run.events.push((t, Event::Equip { slot: i as u8, item }));
        }
    }

    /// The container the player has open: its slots, and what the player carries.
    fn read_menu(host: &dyn Host, player: PlayerRef) -> Option<(MenuRef, Vec<Slot>, Vec<ItemStack>)> {
        let menu = player.container_menu(host)?;
        let mut slots = Vec::new();
        for i in 0..menu.slot_count(host)? {
            let (store, slot) = match menu.slot_backing(host, i) {
                Some(MenuSlotBacking::BlockEntity { level, pos, slot }) => {
                    (Store::Block { dim: dim_index(&level.dimension().id(host)?)?, pos }, slot)
                }
                Some(MenuSlotBacking::Ender(slot)) => (Store::Ender, slot),
                _ => continue,
            };
            slots.push((store, slot as u16, menu.slot(host, i).flatten()));
        }
        if slots.is_empty() { return None }
        let mut pockets: Vec<ItemStack> = player.inventory_slots(host)?.into_iter().map(|(_, s)| s).collect();
        pockets.extend(menu.carried(host).flatten());
        Some((menu, slots, pockets))
    }

    /// What the player moved in or out of the open container since the last look. Read after the level's
    /// tick: the game answers for no menu during its player's own turn.
    fn record_menu(&mut self, host: &dyn Host, player: PlayerRef) {
        let tossed = std::mem::take(&mut self.tossed);
        let Some((menu, slots, pockets)) = Self::read_menu(host, player) else { return };
        let Some((old_menu, old)) = self.menu.take() else { return };
        if old_menu != menu || old.len() != slots.len() { return }
        for (at, slot, stack, put) in transfers(&old, &slots, &self.pockets, &pockets, &tossed) {
            let Some(item) = self.item(host, &stack) else { continue };
            let (spot, run, n) = (spot_of(&at), self.number(), stack.count());
            // Using a chest makes it this run's: an older one no longer breaks it.
            if spot != ENDER { self.claims.claim(spot, run); }
            let one = kind_of(stack);
            if put { self.claims.put(spot, one, run, n) } else { self.claims.take(spot, &one, run, n) }
            self.record_event(if put { Event::Put { at, slot, item } } else { Event::Take { at, slot, item } });
        }
    }

    /// Looks again once the copies have acted, so what they moved is not taken for the player's doing.
    fn look_at_menu(&mut self, host: &dyn Host, player: PlayerRef) {
        self.menu = Self::read_menu(host, player).map(|(menu, slots, pockets)| {
            self.pockets = pockets;
            (menu, slots)
        });
    }
}

/// The way the `i`th stack flies from someone who died: any direction, up to half a block a tick.
fn scatter(t: u32, i: u32) -> [f64; 3] {
    let mut x = (u64::from(t) << 32 | u64::from(i)).wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    let speed = (x & 0xFFFF) as f64 / 65536.0 * 0.5;
    let angle = (x >> 32 & 0xFFFF) as f64 / 65536.0 * std::f64::consts::TAU;
    [-angle.sin() * speed, 0.2, angle.cos() * speed]
}
fn total(stacks: &[ItemStack], like: &ItemStack) -> i64 {
    stacks.iter().filter(|s| s.is_stackable_with(like) || same(s, like)).map(|s| i64::from(s.count())).sum()
}
/// The stack as a kind of item, whatever its size.
fn kind_of(mut s: ItemStack) -> ItemStack {
    let _ = s.set_count(1);
    s
}
fn spot_of(at: &Store) -> Spot {
    match at {
        Store::Block { dim, pos } => (*dim, *pos),
        Store::Ender => ENDER,
    }
}
fn same(a: &ItemStack, b: &ItemStack) -> bool {
    a.same_item(b) && a.same_components(b)
}
type Slot = (Store, u16, Option<ItemStack>);

/// What the player moved between a container and themselves in one tick: which slot, which items, and
/// whether they went in.
fn transfers(old: &[Slot], new: &[Slot], had: &[ItemStack], have: &[ItemStack], tossed: &[ItemStack]) -> Vec<(Store, u16, ItemStack, bool)> {
    let mut kinds: Vec<ItemStack> = Vec::new();
    for (a, b) in old.iter().zip(new) {
        if a.2 == b.2 { continue }
        for s in [&a.2, &b.2].into_iter().flatten() {
            if !kinds.iter().any(|k| same(k, s)) { kinds.push(s.clone()) }
        }
    }
    let mut out = Vec::new();
    for kind in kinds {
        let count = |s: &Option<ItemStack>| s.as_ref().filter(|s| same(s, &kind)).map_or(0, |s| i64::from(s.count()));
        let inside: i64 = old.iter().zip(new).map(|(a, b)| count(&b.2) - count(&a.2)).sum();
        let mine = total(have, &kind) + total(tossed, &kind) - total(had, &kind);
        let n = moved(inside, mine);
        let mut left = n.abs();
        for (a, b) in old.iter().zip(new) {
            let step = (count(&b.2) - count(&a.2)) * n.signum();
            let take = step.min(left);
            if take <= 0 { continue }
            left -= take;
            let mut stack = kind.clone();
            if stack.set_count(take as u32).is_ok() { out.push((a.0, a.1, stack, n > 0)) }
        }
    }
    out
}

// ---- the loop

impl State {
    fn file(host: &dyn ServerHost) -> Option<PathBuf> {
        Some(host.world_dir()?.join("horizon-mod-data").join("echoes").join("session.bin"))
    }
    fn save(&mut self, host: &mut dyn ServerHost, records: &[Record]) {
        let path = self.path.clone();
        if let Some(s) = &mut self.session
            && let Err(e) = s.append(&path, records)
            && let Some(p) = self.owner
        {
            say(host, p, format!("This run could not be saved to disk ({e})."));
        }
    }

    pub fn forget(&mut self) {
        *self = Self { tickets: self.tickets, ..Self::default() };
    }
    pub fn joined(&mut self, host: &mut dyn ServerHost, uuid: u128) {
        let Some(player) = host.players().server_players().into_iter().find(|p| p.uuid() == uuid) else { return };
        if self.session.is_some() { return }
        if let Some(path) = Self::file(host)
            && let Some(s) = Session::load(&path)
        {
            let n = s.echoes.len();
            say(host, player, format!("This world has {n} recorded runs. /echo start picks the loop up again."));
            // A game closed between two runs leaves the player a spectator.
            if player.is_spectator(host) == Some(true) {
                player.set_game_mode(host, GameMode::Survival);
            }
        }
    }
    pub fn left(&mut self, host: &mut dyn ServerHost, uuid: u128) {
        if !self.is_owner(uuid) { return }
        if self.phase != Phase::Off {
            if self.playing() { self.commit(host) }
            self.pause(host);
        }
        self.session = None;
        self.owner = None;
        self.undo = Undo::default();
    }

    pub fn player_died(&mut self, host: &mut dyn ServerHost, entity: u32) -> bool {
        let Some(p) = self.owner.filter(|p| p.entity().id() == entity && self.phase != Phase::Off) else { return false };
        // A second blow before the run is wound up must not drop it all twice.
        if self.playing() { self.record_death(host, p) }
        if let Some(body) = host.living(p.entity()) {
            body.set_health(host, 20.0);
        }
        self.ended = true;
        true
    }

    /// Stops the loop where it is and leaves the world as it stands.
    fn pause(&mut self, host: &mut dyn ServerHost) {
        self.clear_bodies(host);
        self.mobs.let_all_go(host);
        self.release_chunks(host);
        self.forget_moment();
        self.things.clear();
        self.save_undo(host);
        LISTEN.store(false, Relaxed);
        if matches!(self.phase, Phase::Forward { .. }) {
            host.commands().run_command("tick sprint stop");
        }
        if let Some(bar) = self.bar.take() {
            bar.remove(host);
        }
        if let Some(p) = self.owner && p.is_spectator(host) == Some(true) {
            p.set_game_mode(host, GameMode::Survival);
        }
        self.go(Phase::Off);
        self.run = Echo::default();
    }

    /// Keeps the run just played as a copy.
    fn commit(&mut self, host: &mut dyn ServerHost) {
        self.record_loot(host);
        self.flush_drops(host);
        let mut run = std::mem::take(&mut self.run);
        run.events.extend(self.fires.finish());
        run.events.sort_by_key(|(t, _)| *t);
        let Some(s) = &mut self.session else { return };
        // Under a second is a slip, not a run.
        if run.frames.len() < 20 { return self.mobs.forget_run(s) }
        run.number = s.next_number;
        s.next_number += 1;
        s.echoes.push(run);
        if let Err(e) = s.append_run(&self.path, &self.mobs.grown)
            && let Some(p) = self.owner
        {
            say(host, p, format!("This run could not be saved to disk ({e})."));
            return;
        }
        self.mobs.grown.clear();
    }
    fn save_undo(&mut self, host: &mut dyn ServerHost) {
        let path = self.path.with_file_name("undo.bin");
        if let Err(e) = self.undo.save(host, &path)
            && let Some(p) = self.owner
        {
            say(host, p, format!("The world's changes could not be saved to disk ({e})."));
        }
    }

    /// From here on the world can go back to this very moment, the checkpoint `name`.
    fn capture(&mut self, host: &dyn Host, name: &str, run: u32) {
        self.undo.drain();
        self.undo.late = Some(Box::default());
        self.moment = Some(Moment {
            name: name.to_owned(),
            t: self.t,
            run,
            claims: self.claims.clone(),
            fires: self.fires.owners(),
            queues: self.queues.clone(),
            sticky: self.sticky.clone(),
            picks: self.picks.clone(),
            lost: self.mobs.lost(),
            ender: self.owner.and_then(|p| p.ender_chest(host)).unwrap_or_default().into_iter().collect(),
            things: self.things.clone(),
            look: [true; 3],
        });
    }
    fn forget_moment(&mut self) {
        self.moment = None;
        self.undo.late = None;
    }
    /// Copy `number` goes: what is known of the checkpoint holds only if that began there.
    fn doubt_moment(&mut self, number: u32) {
        let after = self.moment.as_ref().zip(self.session.as_ref())
            .is_some_and(|(m, s)| s.echoes.iter().any(|e| e.number == number && e.start > m.t));
        if !after { self.forget_moment() }
    }
    /// Takes up everything where it stood at the checkpoint.
    fn recall(&mut self, host: &mut dyn ServerHost) {
        let (Some(m), Some(s)) = (&self.moment, &self.session) else { return };
        let t = m.t;
        self.t = t;
        self.claims = m.claims.clone();
        self.fires.set_owners(m.fires.clone());
        self.queues = m.queues.clone();
        self.sticky = m.sticky.clone();
        self.picks = m.picks.clone();
        self.things = m.things.clone();
        self.mobs.set_lost(m.lost.clone());
        self.next_deed = self.deeds.partition_point(|d| d.0 <= t);
        for (echo, actor) in s.echoes.iter().zip(&mut self.actors) { *actor = Actor::at(echo, t) }
        if let Some(p) = self.owner {
            for slot in 0..27 {
                let stack = m.ender.iter().find(|(i, _)| *i == slot).map(|(_, s)| s.clone());
                let _ = p.set_ender_chest_slot(host, slot, stack);
            }
        }
    }

    fn restart(&mut self, host: &mut dyn ServerHost) {
        // A checkpoint set in a run that was then thrown away holds what that run did.
        let known = self.moment.as_ref().zip(self.session.as_ref()).is_some_and(|(m, s)| m.name == s.current
            && (m.run == 0 || s.echoes.iter().any(|e| e.number == m.run))
            // Over before it was looked at.
            && s.check(&s.current).is_some_and(|c| !m.look[usize::from(c.dim).min(2)]));
        if !known { self.forget_moment() }
        if let Some(m) = &mut self.moment { m.look = [false; 3] }
        self.things.clear();
        self.clear_bodies(host);
        self.ended = false;
        self.run = Echo::default();
        self.queues.iter_mut().for_each(VecDeque::clear);
        self.hits.clear();
        self.drops.clear();
        self.tossed.clear();
        self.picks.clear();
        self.replayed.clear();
        self.mine.clear();
        self.claims = Claims::default();
        self.blast = None;
        self.mobs.restart();
        self.plan();
        self.sticky.clear();
        self.menu = None;
        self.gear = Default::default();
        self.t = 0;
        let n = self.session.as_ref().map_or(0, |s| s.echoes.len());
        self.actors = (0..n).map(|_| Actor::default()).collect();
        self.undo.rewind();
        self.stale = [true; 3];
        let time = self.session.as_ref().map_or(0, |s| s.clock) + self.moment.as_ref().map_or(0, |m| i64::from(m.t));
        for line in [format!("execute in minecraft:overworld run time set {time}"), "execute in minecraft:overworld run weather clear".into()] {
            host.commands().run_command(&line);
        }
        let near = self.near_start(host);
        if let Some(p) = self.owner {
            if !near { p.set_game_mode(host, GameMode::Spectator); }
            self.strip(host, p);
        }
        self.recall(host);
        self.go(Phase::Reset { there: if near { 3 } else { 0 } });
    }
    /// Whether the player is so close to where the run starts that their game has the ground there.
    fn near_start(&self, host: &dyn ServerHost) -> bool {
        let (Some(p), Some(c)) = (self.owner, self.session.as_ref().and_then(|s| s.check(&s.current))) else { return false };
        let name = DIMS[usize::from(c.dim).min(2)];
        p.dimension(host).is_some_and(|d| d.to_string() == name)
            && p.entity().position(host).is_some_and(|at| dist2([at[0], 0.0, at[2]], [c.pos[0], 0.0, c.pos[2]]) < 64.0 * 64.0)
            && host.level(name).is_some_and(|l| l.is_loaded(host, block_at(c.pos)))
    }

    /// Lists what the mobs will do to the world this time, and every blast.
    fn plan(&mut self) {
        (self.deeds, self.next_deed, self.blasts) = (Vec::new(), 0, Vec::new());
        self.fires = Fires::default();
        let Some(s) = &self.session else { return };
        self.fires = Fires::plan(&s.echoes);
        let mut blast = |t: u32, e: &Event| if let Event::Blast { dim, pos, .. } = e { self.blasts.push((t, *dim, *pos)) };
        for (i, k) in s.tracks.iter().enumerate() {
            if k.void || self.mobs.newest(s, i as u16) != i as u16 { continue }
            for (n, d) in k.deeds.iter().enumerate() {
                self.deeds.push((d.t, i as u16, n));
                blast(d.t, &d.event);
            }
        }
        s.echoes.iter().flat_map(|e| &e.events).for_each(|(t, e)| blast(*t, e));
        self.deeds.sort_by_key(|d| d.0);
    }
    /// The mobs' deeds up to tick `until` that are still to be done; not of those that go another way this time.
    fn coming<'a>(&'a self, s: &'a Session, until: u32) -> impl Iterator<Item = &'a Deed> {
        self.deeds[self.next_deed.min(self.deeds.len())..].iter().take_while(move |d| d.0 <= until)
            .filter(|d| self.mobs.newest(s, d.1) == d.1)
            .filter_map(|d| s.tracks.get(usize::from(d.1))?.deeds.get(d.2))
    }

    fn fail(&mut self, host: &mut dyn ServerHost, why: &str) {
        if let Some(p) = self.owner {
            say(host, p, format!("The loop stopped: {why}. Nothing recorded is lost; /echo start tries again."));
        }
        self.pause(host);
    }

    // -- ticks

    pub fn tick_start(&mut self, host: &mut dyn ServerHost) {
        match self.phase {
            Phase::Play { moving: true } => self.advance(host),
            Phase::Forward { stuck } => {
                if self.t >= self.target {
                    host.commands().run_command("tick sprint stop");
                    self.begin(host);
                } else if self.next_tick_loaded(host) || stuck > 400 {
                    // What still waits for a place that will not load is given up, or every tick would wait.
                    if stuck > 400 { self.queues.iter_mut().for_each(VecDeque::clear) }
                    self.advance(host);
                    self.phase = Phase::Forward { stuck: 0 };
                } else {
                    self.hold_chunks(host);
                    self.phase = Phase::Forward { stuck: stuck + 1 };
                }
            }
            _ => {}
        }
    }

    /// Moves the clock on one tick and hands out what the copies do in it.
    fn advance(&mut self, host: &mut dyn ServerHost) {
        self.t += 1;
        let Some(s) = &self.session else { return };
        let mut ender = Vec::new();
        // The mobs first: a blast comes before the player's things fall where it killed them.
        let due: Vec<Deed> = self.coming(s, self.t).cloned().collect();
        self.next_deed = self.deeds.partition_point(|d| d.0 <= self.t);
        for d in due {
            if let Some((dim, _)) = d.event.place() && let Some(q) = self.queues.get_mut(usize::from(dim)) { q.push_back((d.run, d.event)) }
        }
        for (echo, actor) in s.echoes.iter().zip(&mut self.actors) {
            while let Some((t, event)) = echo.events.get(actor.next) {
                if *t > self.t { break }
                actor.next += 1;
                match event {
                    Event::Equip { slot, item } => {
                        actor.gear[usize::from(*slot).min(5)] = *item;
                        actor.dirty = true;
                    }
                    Event::Swing => actor.swing = true,
                    Event::Put { at: Store::Ender, .. } | Event::Take { at: Store::Ender, .. } => ender.push((echo.number, event.clone())),
                    other => if let Some((dim, _)) = other.place()
                        && let Some(q) = self.queues.get_mut(usize::from(dim))
                    {
                        q.push_back((echo.number, other.clone()));
                    },
                }
            }
        }
        for (run, e) in ender { self.act_ender(host, run, &e) }
        if self.t % 20 == 1 { self.hold_chunks(host) }
    }

    /// Whether every place the copies act in next tick is loaded, so none of it comes late.
    fn next_tick_loaded(&self, host: &dyn ServerHost) -> bool {
        let Some(s) = &self.session else { return true };
        if self.queues.iter().any(|q| !q.is_empty()) { return false }
        let ready = |(dim, pos): (u8, [i32; 3])| DIMS.get(usize::from(dim))
            .is_none_or(|d| host.level(d).is_some_and(|l| l.is_loaded(host, pos))) && !self.undo.waits(chunk_of(dim, pos));
        self.coming(s, self.t + 1).filter_map(|d| d.event.place()).all(ready) && s.echoes.iter().zip(&self.actors).all(|(echo, actor)| {
            echo.events[actor.next.min(echo.events.len())..].iter()
                .take_while(|(t, _)| *t <= self.t + 1)
                .filter_map(|(_, e)| e.place())
                .all(ready)
        })
    }

    /// Keeps the chunks loaded where copies are about to be, and those they have worked in: a furnace one of
    /// them lit has to go on burning after they walk away.
    fn hold_chunks(&mut self, host: &mut dyn ServerHost) {
        let (Some(tickets), Some(s)) = (self.tickets, &self.session) else { return };
        let mut want = self.sticky.clone();
        // And those where the next run starts, so that it can at once.
        if let Some(c) = s.check(&s.current) {
            let (d, x, z) = chunk_of(c.dim.min(2), block_at(c.pos));
            want.extend((-2..=2).flat_map(|dx| (-2..=2).map(move |dz| (d, x + dx, z + dz))));
        }
        let from = self.t;
        let mut lying = Vec::new();
        for e in self.coming(s, from + AHEAD) {
            if let Some((d, p)) = e.event.place() {
                want.insert(chunk_of(d, p));
                if matches!(e.event, Event::Item { .. }) { lying.push(chunk_of(d, p)) }
            }
        }
        self.sticky.extend(lying);
        for (echo, actor) in s.echoes.iter().zip(&self.actors) {
            if from + AHEAD < echo.start || from > echo.end() { continue }
            for (_, e) in echo.events[actor.next.min(echo.events.len())..].iter().take_while(|(t, _)| *t <= from + AHEAD) {
                if let Some((d, p)) = e.place() {
                    want.insert(chunk_of(d, p));
                    if matches!(e, Event::Put { .. } | Event::Block { .. }) { self.sticky.insert(chunk_of(d, p)); }
                }
            }
        }
        for dim in 0..3u8 {
            if want.iter().any(|c| c.0 == dim) && host.level(DIMS[usize::from(dim)]).is_none() {
                // A dimension nobody has entered since the game started is closed; a command run in it opens it.
                host.commands().run_command(&format!("execute in {} run seed", DIMS[usize::from(dim)]));
            }
        }
        let old: Vec<_> = self.chunks.difference(&want).copied().collect();
        for c in old {
            force(host, tickets, c, false);
            self.chunks.remove(&c);
        }
        for c in want {
            if !self.chunks.contains(&c) && force(host, tickets, c, true) { self.chunks.insert(c); }
        }
    }
    fn release_chunks(&mut self, host: &mut dyn ServerHost) {
        if let Some(tickets) = self.tickets {
            for c in std::mem::take(&mut self.chunks) { force(host, tickets, c, false); }
        }
    }

    pub fn tick_end(&mut self, host: &mut dyn ServerHost, pressed: u8) {
        if self.phase == Phase::Off { return }
        let Some(player) = self.owner else { return };
        self.waited += 1;
        if FELL.swap(false, Relaxed) && self.playing() { self.player_died(host, player.entity().id()); }
        if pressed & 2 != 0 { self.toggle(host) }
        if pressed & 1 != 0 { self.checkpoint(host, None) }
        if pressed & 4 != 0 && self.playing() { self.ended = true }
        match self.phase {
            Phase::Off | Phase::Forward { .. } => {}
            Phase::Reset { there } => self.reset(host, player, there),
            Phase::Play { .. } => if self.ended {
                self.commit(host);
                self.restart(host);
            },
        }
        self.undo.drain();
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks % 200 == 0 { self.save_undo(host) }
        self.show_clock(host, player);
    }

    /// Takes everything the run gave the player.
    fn strip(&mut self, host: &mut dyn ServerHost, player: PlayerRef) {
        if let Some(menu) = player.container_menu(host) { menu.discard_carried(host); }
        let _ = player.take_inventory(host);
        player.set_respawn_config(host, None);
        player.entity().clear_fire(host);
        if let Some(body) = host.living(player.entity()) { body.remove_all_effects(host); }
        let base = self.session.as_ref().and_then(|s| s.check("")).map(|c| c.ender.clone()).unwrap_or_default();
        for slot in 0..27 {
            let item = base.iter().find(|(i, _)| *i == slot).map(|(_, i)| *i);
            let stack = item.zip(self.session.as_ref()).and_then(|(i, s)| host.item_from_snbt(s.text(i)));
            let _ = player.set_ender_chest_slot(host, slot, stack);
        }
    }

    /// Waits at the start of the run until the world around it is as it was.
    fn reset(&mut self, host: &mut dyn ServerHost, player: PlayerRef, there: u32) {
        let Some(c) = self.session.as_ref().and_then(|s| s.check(&s.current)).cloned() else {
            return self.fail(host, "the start of the run is missing");
        };
        let dim = c.dim.min(2);
        let name = DIMS[usize::from(dim)];
        let here = player.dimension(host).is_some_and(|d| d.to_string() == name);
        if self.waited == 1 {
            if here { player.entity().teleport_to(host, c.pos, Some(c.rot)); }
            else { player.entity().teleport_to_level(host, name, c.pos, Some(c.rot)); }
            self.hold_chunks(host);
            if there < 3 { return }
        }
        let ready = here && !self.stale[usize::from(dim)] && host.level(name)
            .is_some_and(|l| l.is_loaded(host, block_at(c.pos)) && !self.undo.busy(host, l, dim));
        if !ready {
            if !here && self.waited % 40 == 0 { player.entity().teleport_to_level(host, name, c.pos, Some(c.rot)); }
            if self.waited > 1200 { self.fail(host, "the start of the run did not load") }
            return;
        }
        // A few ticks for the client to have the ground before it can fall through it.
        if there < 3 {
            self.phase = Phase::Reset { there: there + 1 };
            return;
        }
        self.target = c.tick;
        if self.t >= self.target {
            self.begin(host);
        } else {
            host.commands().run_command("tick sprint 1000000");
            self.go(Phase::Forward { stuck: 0 });
        }
    }

    /// Hands the player their run.
    fn begin(&mut self, host: &mut dyn ServerHost) {
        let Some(player) = self.owner else { return };
        let Some(c) = self.session.as_ref().and_then(|s| s.check(&s.current)).cloned() else { return };
        player.entity().teleport_to(host, c.pos, Some(c.rot));
        player.entity().set_fall_distance(host, 0.0);
        self.restore(host, player, &c);
        player.set_game_mode(host, match c.mode { 1 => GameMode::Creative, 2 => GameMode::Adventure, _ => GameMode::Survival });
        self.anchor = c.pos;
        if c.tick > 0 && self.moment.is_none() { self.capture(host, &c.name, 0) }
        self.run = Echo { start: self.t + 1, ..Echo::default() };
        if let Some(s) = &self.session { self.mobs.mark(s) }
        self.go(Phase::Play { moving: false });
        self.bar_for(host, player);
        let n = self.session.as_ref().map_or(1, |s| s.next_number);
        player.title_times(host, 5, 30, 10);
        let _ = player.title(host, Text::literal(format!("Run {n}")));
    }

    fn restore(&mut self, host: &mut dyn ServerHost, player: PlayerRef, c: &Checkpoint) {
        let Some(s) = &self.session else { return };
        for (slot, item) in &c.slots {
            let stack = host.item_from_snbt(s.text(*item));
            let _ = player.set_inventory_slot(host, *slot, stack);
        }
        player.set_selected_slot(host, usize::from(c.selected));
        player.set_food_level(host, c.food);
        player.set_saturation(host, c.saturation);
        player.set_exhaustion(host, c.exhaustion);
        player.set_experience_levels(host, c.levels);
        let need = player.xp_needed_for_next_level(host).unwrap_or(0);
        player.set_experience_points(host, (c.progress * need as f32).round() as i32);
        if let Some(body) = host.living(player.entity()) {
            for e in &c.effects {
                if let Some(key) = host.effect_key(s.text(e.id)) {
                    body.add_effect(host, &ActiveEffect::new(key, e.duration, e.amplifier, false, true, true));
                }
            }
            body.set_absorption(host, c.absorption);
            body.set_health(host, c.health.max(1.0));
        }
    }

    /// The player as they are now.
    fn snapshot(&mut self, host: &mut dyn ServerHost, player: PlayerRef, name: &str) -> Option<Checkpoint> {
        let dim = dim_index(&player.dimension(host)?.to_string())?;
        let me = player.entity();
        let body = host.living(me);
        let effects = body.and_then(|b| b.effects(host)).unwrap_or_default();
        let slots = player.inventory_slots(host).unwrap_or_default();
        let ender = player.ender_chest(host).unwrap_or_default();
        let food = player.food(host);
        let xp = player.experience(host);
        Some(Checkpoint {
            name: name.to_owned(),
            tick: self.t,
            dim,
            pos: me.position(host)?,
            rot: me.rotation(host)?,
            slots: slots.iter().filter_map(|(i, s)| Some((*i, self.item(host, s)?))).collect(),
            ender: ender.iter().filter_map(|(i, s)| Some((*i, self.item(host, s)?))).collect(),
            mode: match player.game_mode(host) { Some(GameMode::Creative) => 1, Some(GameMode::Adventure) => 2, _ => 0 },
            selected: player.selected_slot(host).unwrap_or(0) as u8,
            health: body.and_then(|b| b.health(host)).unwrap_or(20.0),
            absorption: body.and_then(|b| b.absorption(host)).unwrap_or(0.0),
            food: food.as_ref().map_or(20, |f| f.level),
            saturation: food.as_ref().map_or(5.0, |f| f.saturation),
            exhaustion: food.as_ref().map_or(0.0, |f| f.exhaustion),
            levels: xp.as_ref().map_or(0, |x| x.level),
            progress: xp.as_ref().map_or(0.0, |x| x.progress),
            effects: effects.iter().map(|e| Effect { id: { let id = e.id.id(host); self.text(&id) }, duration: e.duration, amplifier: e.amplifier }).collect(),
        })
    }

    fn checkpoint(&mut self, host: &mut dyn ServerHost, name: Option<&str>) {
        let Some(player) = self.owner else { return };
        if self.phase != (Phase::Play { moving: true }) {
            return say(host, player, "A checkpoint can be set once the clock runs.");
        }
        let count = self.session.as_ref().map_or(0, |s| s.checks.len());
        let name = name.map_or_else(|| format!("cp{count}"), str::to_owned);
        if name == "start" { return say(host, player, "\"start\" is the start of the loop; pick another name.") }
        let Some(c) = self.snapshot(host, player, &name) else {
            return say(host, player, "Checkpoints work in the Overworld, the Nether and the End.");
        };
        if let Some(s) = &mut self.session {
            s.set_check(c.clone());
            s.current = name.clone();
        }
        self.save(host, &[Record::Check(&c), Record::Current(&name)]);
        self.capture(host, &name, self.number());
        say(host, player, format!("Checkpoint {name} at {}. New runs start here; /echo goto start goes back to the beginning.", clock(self.t)));
    }

    // -- acting out

    pub fn level_tick(&mut self, host: &mut dyn ServerHost, level: LevelRef) {
        if self.phase == Phase::Off { return }
        let Some(dim) = dim_at(host, level) else { return };
        if self.stale[usize::from(dim)] { self.stale[usize::from(dim)] = !self.mobs.sweep(host, level); }
        self.undo.put_back(host, level, dim);
        let t = self.t;
        if self.stale[usize::from(dim)] { return }
        self.record_loot(host);
        self.mobs.killer = self.owner.filter(|p| p.level(host) == Some(level)).map(PlayerRef::entity);
        let playing = matches!(self.phase, Phase::Play { .. });
        if let Some(m) = &mut self.moment && std::mem::take(&mut m.look[usize::from(dim)]) && playing && t <= m.t + 2 {
            m.things.extend(self.mobs.things(host, level, dim));
            self.undo.look(host, level, dim);
        }
        let Some(s) = &mut self.session else { return };
        if playing && !self.things.is_empty() { self.mobs.revive(host, level, dim, s, t, &mut self.things) }
        match self.phase {
            Phase::Play { moving: true } => self.mobs.tick(host, level, dim, s, t, self.run.start),
            Phase::Play { moving: false } => self.mobs.idle(host, level, dim, s, t),
            Phase::Forward { .. } => self.mobs.tick(host, level, dim, s, t, 1),
            _ => return,
        }
        let here = self.owner.filter(|p| self.playing() && p.level(host) == Some(level));
        if let Some(p) = here { self.record_menu(host, p) }
        let queue = std::mem::take(&mut self.queues[usize::from(dim)]);
        let mut late = HashSet::new();
        for (run, e) in queue {
            let Some((_, pos)) = e.place() else { continue };
            let chunk = chunk_of(dim, pos);
            // Order matters inside a chunk: what follows a waiting event there waits with it.
            if late.contains(&chunk) || self.undo.waits(chunk) || !level.is_loaded(host, pos) {
                late.insert(chunk);
                self.queues[usize::from(dim)].push_back((run, e));
                continue;
            }
            self.act(host, level, dim, run, &e);
        }
        self.record_loot(host);
        self.pick_up(host, level, dim);
        if let Some(p) = here { self.look_at_menu(host, p) }
        self.move_bodies(host, level, dim);
    }

    fn act(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8, run: u32, e: &Event) {
        if let Event::Put { at: Store::Block { pos, .. }, .. } | Event::Take { at: Store::Block { pos, .. }, .. } = e {
            self.note_box(host, level, dim, *pos);
        }
        let Some(s) = &self.session else { return };
        match e {
            Event::Block { pos, state, .. } => {
                let text = s.text(*state).to_owned();
                let Some(new) = *self.states.entry(*state).or_insert_with(|| host.block_state_id(&text)) else { return };
                let Some(old) = level.block_state(host, *pos) else { return };
                // Whoever did something here last in the order of the runs has the say, whenever the others come by.
                if !self.claims.claim((dim, *pos), run) || old == new { return }
                let was = host.block_state_string(old).unwrap_or_default();
                let (from, to) = (name_of(&was), name_of(&text));
                if to == FIRE { self.fires.take((dim, *pos), run) }
                let empty = matches!(to, "minecraft:air" | "minecraft:cave_air" | "minecraft:water" | "minecraft:lava");
                if empty && !matches!(from, "minecraft:air" | "minecraft:cave_air" | "minecraft:water" | "minecraft:lava") {
                    let _ = level.block_break_effect(host, *pos, old);
                }
                // A block put down goes the way a player's does, which is what wakes a wither or grows a door's top.
                if empty || from == to || matches!(to, "minecraft:fire" | "minecraft:soul_fire" | "minecraft:nether_portal") {
                    let _ = level.set_block(host, *pos, new, BlockUpdateFlags::NEIGHBORS | BlockUpdateFlags::CLIENTS);
                } else {
                    let _ = level.place_block(host, *pos, new, true);
                }
            }
            Event::Item { pos, vel, delay, item, .. } => {
                if let Some(stack) = host.item_from_snbt(s.text(*item)) {
                    // The copy that comes to pick it up gets it, not whoever stands there now.
                    let delay = (*delay).max(saved_for(host, s, run, self.t, *pos, &stack));
                    let _ = level.spawn_item_with_motion(host, pos[0], pos[1], pos[2], stack, *vel, delay);
                }
            }
            Event::Put { at: Store::Block { pos, .. }, slot, item } => {
                let Some(stack) = host.item_from_snbt(s.text(*item)) else { return };
                let left = shift(host, level, *pos, *slot, &stack, true);
                if left < stack.count() {
                    self.claims.claim((dim, *pos), run);
                    self.claims.put((dim, *pos), kind_of(stack.clone()), run, stack.count() - left);
                }
                if left > 0 {
                    // No chest, or a full one: the items land on the spot instead of being lost.
                    let mut rest = stack;
                    if rest.set_count(left).is_ok() {
                        let [x, y, z] = pos.map(f64::from);
                        let _ = level.spawn_item(host, x + 0.5, y + 1.1, z + 0.5, rest, 10);
                    }
                }
            }
            Event::Take { at: Store::Block { pos, .. }, slot, item } => {
                if let Some(mut stack) = host.item_from_snbt(s.text(*item)) {
                    // What a newer run took first is gone from here, but this one had it all the same. What a newer
                    // run brought stays.
                    self.claims.claim((dim, *pos), run);
                    let (spot, kind) = ((dim, *pos), kind_of(stack.clone()));
                    let n = self.claims.free(spot, &kind, run, held_in(host, level, *pos, &stack)).min(stack.count());
                    if n > 0 && stack.set_count(n).is_ok() {
                        let left = shift(host, level, *pos, *slot, &stack, false);
                        self.claims.take(spot, &kind, run, n.saturating_sub(left));
                    }
                }
            }
            Event::Pick { pos, item, .. } => {
                if let Some(stack) = host.item_from_snbt(s.text(*item)) {
                    self.picks.push((self.t + PATIENCE, dim, *pos, stack));
                }
            }
            Event::Hit { kind, pos, amount, track, .. } => {
                let kind = s.text(*kind).to_owned();
                self.hit(host, level, dim, &kind, *pos, *amount, *track, run);
            }
            Event::Shoot { kind, pos, vel, nbt, .. } => {
                let kind = s.text(*kind).to_owned();
                if let Some(Tag::Compound(mut nbt)) = take_nbt(&mut In(nbt), 0) {
                    nbt.insert("Motion".into(), doubles(*vel));
                    if let Some(e) = summon(host, dim, &kind, *pos, nbt) { self.replayed.insert(e.id()); }
                }
            }
            // No source: it hurts whoever stands there now, and nobody gets the blame.
            Event::Blast { pos, radius, .. } => {
                let _ = level.explode(host, None, *pos, *radius, false, ExplosionInteraction::None, ExplosionSettings::default());
            }
            Event::Burn { pos, from, old, new, .. } => {
                // Only while the fire it came from burns, on what it burnt then: put out in time, it spares the rest.
                let name = |p: [i32; 3]| level.block_state(host, p).and_then(|b| host.block_state_string(b)).unwrap_or_default();
                let (was, to) = (s.text(*old), s.text(*new).to_owned());
                let lava = from == pos && name_of(&to) == FIRE;
                if !self.fires.follows((dim, *from), run) || name_of(&name(*pos)) != name_of(was) || !(lava || name_of(&name(*from)) == FIRE) { return }
                let Some(state) = *self.states.entry(*new).or_insert_with(|| host.block_state_id(&to)) else { return };
                if !self.claims.claim((dim, *pos), run) { return }
                if name_of(&to) == FIRE { self.fires.take((dim, *pos), run) }
                let _ = level.set_block(host, *pos, state, BlockUpdateFlags::NEIGHBORS | BlockUpdateFlags::CLIENTS);
            }
            Event::Free { pos, .. } => self.fires.take((dim, *pos), run),
            Event::Xp { pos: [x, y, z], amount, .. } => { let _ = level.award_experience(host, *x, *y, *z, *amount); }
            Event::Crystal { pos } => {
                let near = level.entities_in(host, pos.map(|v| v - 2.0), pos.map(|v| v + 2.0)).unwrap_or_default();
                for e in near {
                    if e.kind(host).is_some_and(|k| k.id(host) == "minecraft:end_crystal") {
                        e.hurt(host, "minecraft:player_attack", 10.0, None, None);
                    }
                }
            }
            _ => {}
        }
    }

    /// Copies take the items they took. One that isn't there, because the player got to it first, is let go.
    fn pick_up(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8) {
        let t = self.t;
        self.picks.retain_mut(|(until, d, pos, want)| {
            if *d != dim { return true }
            let mut found: Vec<(f64, ItemEntityRef, u32)> = level
                .entities_in(host, pos.map(|v| v - REACH), pos.map(|v| v + REACH)).unwrap_or_default().into_iter()
                .filter_map(|e| {
                    let item = host.item_entity(e).filter(|_| !self.mine.contains(&e.id()))?;
                    let stack = item.stack(host).filter(|s| same(s, want))?;
                    Some((dist2(e.position(host)?, *pos), item, stack.count()))
                }).collect();
            found.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut left = want.count();
            for (_, item, n) in found {
                if left == 0 { break }
                item.entity().play_sound(host, "minecraft:entity.item.pickup", 0.2, 1.6);
                if n <= left {
                    item.entity().discard(host);
                    left -= n;
                } else {
                    let mut rest = want.clone();
                    if rest.set_count(n - left).is_ok() { let _ = item.set_stack(host, rest); }
                    left = 0;
                }
            }
            left > 0 && t < *until && want.set_count(left).is_ok()
        });
    }

    fn act_ender(&mut self, host: &mut dyn ServerHost, run: u32, e: &Event) {
        let (Some(p), Some(s)) = (self.owner, &self.session) else { return };
        let (put, slot, item) = match e {
            Event::Put { slot, item, .. } => (true, *slot, *item),
            Event::Take { slot, item, .. } => (false, *slot, *item),
            _ => return,
        };
        let Some(mut stack) = host.item_from_snbt(s.text(item)) else { return };
        let have: HashMap<u32, ItemStack> = p.ender_chest(host).unwrap_or_default().into_iter().collect();
        let kind = kind_of(stack.clone());
        let there = have.values().filter(|s| same(s, &stack)).map(ItemStack::count).sum();
        let mut left = if put { stack.count() } else { self.claims.free(ENDER, &kind, run, there).min(stack.count()) };
        let all = left;
        let most = host.max_stack_size(stack.item()).unwrap_or(64).max(1);
        for i in std::iter::once(u32::from(slot)).chain(0..27) {
            if left == 0 { break }
            let there = have.get(&i);
            if there.is_some_and(|t| !same(t, &stack)) { continue }
            let n = there.map_or(0, ItemStack::count);
            let to = if put { (n + left).min(most) } else { n.saturating_sub(left) };
            let done = to.abs_diff(n);
            if done == 0 { continue }
            left -= done;
            let next = (to > 0 && stack.set_count(to).is_ok()).then(|| stack.clone());
            let _ = p.set_ender_chest_slot(host, i, next);
        }
        if put { self.claims.put(ENDER, kind, run, all - left) } else { self.claims.take(ENDER, &kind, run, all - left) }
    }

    /// Does an earlier run's damage again to the mob it was done to, or the nearest of its kind. It is
    /// taken straight off its health, so a hundred copies' hits in one tick all count.
    #[allow(clippy::too_many_arguments)]
    fn hit(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8, kind: &str, pos: [f64; 3], amount: f32, track: u16, run: u32) {
        let target = if track != NO_TRACK {
            let Some(s) = &self.session else { return };
            self.mobs.struck(self.mobs.newest(s, track), self.t);
            self.mobs.entity_of(s, track, dim, run)
        } else {
            let near = if kind == DRAGON { level.all_entities(host) }
                else { level.entities_in(host, pos.map(|v| v - 6.0), pos.map(|v| v + 6.0)) };
            near.unwrap_or_default().into_iter()
                .filter(|e| e.is_alive(host) == Some(true) && e.kind(host).is_some_and(|k| k.id(host) == kind))
                .filter_map(|e| Some((e, dist2(e.position(host)?, pos))))
                .min_by(|a, b| a.1.total_cmp(&b.1)).map(|(e, _)| (e, Force::Full))
        };
        let Some((e, force)) = target else { return };
        // The kill is the player's, for the loot and experience only a player's kill gives.
        let me = self.owner.filter(|p| p.level(host) == Some(level)).map(PlayerRef::entity);
        e.set_invulnerable_time(host, 0);
        let body = host.living(e);
        match body.and_then(|b| b.health(host)) {
            // The last blow took what was left, give or take a rounding. A mob on its path dies when the path ends.
            Some(hp) if kind != DRAGON && (force != Force::Full || hp > amount + 0.01) => {
                // A scratch for the red flash and the cry, by nobody it could go after.
                e.hurt(host, "minecraft:player_attack", 0.001, None, None);
                if let Some(b) = body { 
                    b.set_health(host, match force {
                        Force::Full => hp - amount,
                        Force::Spare => (hp - amount).max(hp.min(1.0)),
                        Force::None => hp,
                    });
                }
            }
            Some(_) if kind != DRAGON => { e.hurt(host, "minecraft:player_attack", 100_000.0, None, me); }
            _ => { e.hurt(host, "minecraft:player_attack", amount, None, me); }
        }
    }

    fn move_bodies(&mut self, host: &mut dyn ServerHost, level: LevelRef, dim: u8) {
        let (Some(s), Some(player)) = (&self.session, self.owner) else { return };
        let draw = !self.hidden && matches!(self.phase, Phase::Play { .. });
        let near = player.level(host).filter(|l| *l == level).and_then(|_| player.entity().position(host));
        let mut profile = None;
        for (echo, actor) in s.echoes.iter().zip(&mut self.actors) {
            let frame = echo.frame(self.t).filter(|f| draw && f.dim == dim);
            let shown = actor.body.as_ref().is_some_and(|b| b.dim == dim);
            let frame = frame.filter(|f| {
                // Wider to come back than to go, so it doesn't flicker at the edge.
                let gap = if shown { NEAR } else { NEAR + 0.5 };
                near.is_none_or(|p| dist2(p, f.pos.map(f64::from)) > gap * gap)
            });
            let Some(f) = frame else {
                if shown && let Some(b) = actor.body.take() {
                    // A puff where the run ended.
                    if self.t > echo.end() { b.entity.broadcast_event(host, 60); }
                    b.entity.discard(host);
                }
                continue;
            };
            let pos = f.pos.map(f64::from);
            if !shown {
                if !level.is_loaded(host, pos.map(|v| v.floor() as i32)) { continue }
                let profile = profile.get_or_insert_with(|| profile_nbt(host, player));
                let Some(entity) = summon(host, dim, "minecraft:mannequin", pos, body_nbt(profile, echo.number)) else { continue };
                entity.set_saved(host, false);
                actor.body = Some(Body { entity, dim, last: None });
                actor.dirty = true;
            }
            let Some(b) = &mut actor.body else { continue };
            if b.last != Some(*f) {
                let (yaw, pitch) = (unpack_angle(f.yaw), unpack_angle(f.pitch));
                if !b.entity.teleport_to(host, pos, Some([yaw, pitch])) {
                    // Something took the body away: make another next tick.
                    actor.body = None;
                    continue;
                }
                b.entity.set_head_yaw(host, yaw);
                if b.last.map(|l| l.pose) != Some(f.pose) {
                    b.entity.set_pose(host, POSES[usize::from(f.pose).min(5)], true);
                }
                b.last = Some(*f);
            }
            let Some(living) = host.living(b.entity) else { continue };
            if std::mem::take(&mut actor.dirty) {
                for (slot, item) in SLOTS.into_iter().zip(actor.gear) {
                    let stack = host.item_from_snbt(s.text(item));
                    let _ = living.set_equipment(host, slot, stack);
                }
            }
            if std::mem::take(&mut actor.swing) { living.swing(host, Hand::Main, false); }
        }
    }

    fn clear_bodies(&mut self, host: &mut dyn ServerHost) {
        for a in &mut self.actors {
            if let Some(b) = a.body.take() { b.entity.discard(host); }
        }
    }

    // -- what the player sees and types

    fn bar_for(&mut self, host: &mut dyn ServerHost, player: PlayerRef) {
        if self.bar.is_some() { return }
        // One kept from a session that was cut short is in the way of a new one.
        for b in host.boss_bars() {
            if b.id(host).as_deref() == Some(BAR) { b.remove(host); }
        }
        if let Ok(Some(bar)) = host.create_boss_bar(BAR, Text::literal("Echoes")) {
            bar.set_max(host, LIMIT as i32);
            bar.add_player(host, player);
            self.bar = Some(bar);
        }
    }

    fn show_clock(&mut self, host: &mut dyn ServerHost, player: PlayerRef) {
        let Some(s) = &self.session else { return };
        match self.phase {
            Phase::Play { moving } => if let Some(bar) = self.bar && (self.t % 2 == 0 || !moving) {
                let wait = if moving { "" } else { "  (move to start)" };
                let _ = bar.set_name(host, Text::literal(format!("Run {}   {}{wait}", s.next_number, clock(self.t))));
                bar.set_value(host, self.t.min(LIMIT) as i32);
                bar.set_color(host, if self.t < LIMIT { BossBarColor::Green } else { BossBarColor::Red });
            },
            Phase::Forward { .. } => if self.t % 20 == 0 {
                let _ = player.action_bar(host, Text::literal(format!("Rewinding to {}   {}", clock(self.target), clock(self.t))));
            },
            Phase::Off => {}
            Phase::Reset { .. } => if self.waited > 10 { let _ = player.action_bar(host, Text::literal("Going back...")); }
        }
    }

    fn toggle(&mut self, host: &mut dyn ServerHost) {
        self.hidden = !self.hidden;
        if let Some(p) = self.owner {
            let _ = p.action_bar(host, Text::literal(if self.hidden { "Echoes hidden (they still act)" } else { "Echoes shown" }));
        }
    }

    pub fn command(&mut self, host: &mut dyn ServerHost, player: Option<PlayerRef>, word: &str, name: Option<&str>) {
        let Some(player) = player else { return };
        match word {
            "start" => return self.start(host, player),
            "" => {
                for line in [
                    "/echo start: begin the loop. Every run, the world and your things go back to how they are at that moment.",
                    "Die or /echo end: finish the run and keep it as a copy. /echo discard: restart without keeping it.",
                    "/echo checkpoint [name] (K): new runs start here. /echo goto <name>, or goto start.",
                    "/echo hide (J): hide the copies. /echo undo: remove the last copy. /echo stop.",
                    "/echo list: the copies and checkpoints. /echo delete <number>: remove that copy. /echo delete everything.",
                ] { say(host, player, line) }
                return;
            }
            _ => {}
        }
        if self.owner != Some(player) || self.phase == Phase::Off {
            return say(host, player, "The loop is not running here. /echo start begins it.");
        }
        match word {
            "stop" => {
                if !matches!(self.phase, Phase::Play { .. }) { return say(host, player, "Wait for the run to start, then stop.") }
                self.commit(host);
                self.pause(host);
                say(host, player, "Loop stopped. The world stays as it is now. /echo start continues the loop, which puts the world back again.");
            }
            "end" => if self.playing() { self.ended = true },
            "discard" => if self.playing() {
                if let Some(s) = &mut self.session { self.mobs.forget_run(s) }
                self.restart(host);
            },
            "undo" => {
                if !self.playing() { return say(host, player, "Wait for the run to start.") }
                if let Some(n) = self.session.as_ref().and_then(|s| Some(s.echoes.last()?.number)) { self.doubt_moment(n) }
                let Some(gone) = self.session.as_mut().and_then(|s| {
                    let n = s.echoes.last()?.number;
                    s.remove(n).then_some(n)
                }) else { return say(host, player, "There is no copy to remove.") };
                self.save(host, &[Record::Undo]);
                if let Some(s) = &mut self.session { self.mobs.forget_run(s) }
                say(host, player, format!("Removed copy {}. Starting over without this run.", gone));
                self.clear_bodies(host);
                self.restart(host);
            }
            "hide" => self.toggle(host),
            "list" => {
                let Some(s) = &self.session else { return };
                let mut lines = vec![format!("{} copies. Runs start from {}.", s.echoes.len(), if s.current.is_empty() { "the beginning" } else { &s.current })];
                // The newest thirty: more would push the rest out of the chat.
                let shown: Vec<String> = s.echoes.iter().rev().take(30).map(|e| format!("{} ({})", e.number, clock(e.end()))).collect();
                if !shown.is_empty() {
                    let more = if s.echoes.len() > shown.len() { ", and older ones" } else { "" };
                    lines.push(format!("  Copies, and when each ends: {}{more}", shown.join(", ")));
                }
                lines.extend(s.checks.iter().filter(|c| !c.name.is_empty()).map(|c| format!("  {} at {} in {}", c.name, clock(c.tick), DIMS[usize::from(c.dim).min(2)].trim_start_matches("minecraft:"))));
                for l in lines { say(host, player, l) }
            }
            "checkpoint" => self.checkpoint(host, name),
            "goto" => {
                if !self.playing() { return say(host, player, "Wait for the run to start.") }
                let name = name.unwrap_or("start");
                let name = if name == "start" { "" } else { name };
                if !name.is_empty() && self.session.as_ref().is_none_or(|s| s.check(name).is_none()) {
                    return say(host, player, format!("There is no checkpoint {name}. /echo list shows them."));
                }
                self.commit(host);
                if let Some(s) = &mut self.session { s.current = name.to_owned() }
                self.save(host, &[Record::Current(name)]);
                self.restart(host);
            }
            "delete" if name != Some("everything") => {
                if !self.playing() { return say(host, player, "Wait for the run to start.") }
                let Some(number) = name.and_then(|n| n.parse().ok()) else { return };
                self.doubt_moment(number);
                if !self.session.as_mut().is_some_and(|s| s.remove(number)) {
                    return say(host, player, format!("There is no copy {number}. /echo list shows them."));
                }
                self.save(host, &[Record::Remove(number)]);
                // The run being played was made with that copy around, so it goes too.
                if let Some(s) = &mut self.session { self.mobs.forget_run(s) }
                say(host, player, format!("Deleted copy {number}. Starting over without this run."));
                self.clear_bodies(host);
                self.restart(host);
            }
            "delete" => {
                self.pause(host);
                self.session = None;
                self.undo = Undo::default();
                let _ = std::fs::remove_file(&self.path);
                let _ = std::fs::remove_file(self.path.with_file_name("undo.bin"));
                say(host, player, "Every recorded run in this world is deleted. The world stays as it is now.");
            }
            _ => {}
        }
    }

    fn start(&mut self, host: &mut dyn ServerHost, player: PlayerRef) {
        if self.phase != Phase::Off { return say(host, player, "The loop is already running.") }
        if host.players().server_players().len() != 1 || !player.is_singleplayer_owner(host) {
            return say(host, player, "Echoes only runs in a single-player world with nobody else in it.");
        }
        let Some(path) = Self::file(host) else { return };
        // Copies must not shove the player about.
        for line in ["team add echoes", "team modify echoes collisionRule never"] { host.commands().run_command(line); }
        self.path = path;
        self.owner = Some(player);
        if self.session.is_none() {
            self.undo = Undo::load(host, &self.path.with_file_name("undo.bin"));
            self.session = Session::load(&self.path);
        }
        LISTEN.store(true, Relaxed);
        if let Some(s) = &self.session {
            self.mobs.learn(s);
            return self.restart(host);
        }
        // The first run: this very moment is what every later one goes back to.
        let clock = host.level(DIMS[0]).and_then(|l| l.clock_time(host)).unwrap_or(0);
        self.undo = Undo::default();
        let _ = std::fs::remove_file(self.path.with_file_name("undo.bin"));
        self.mobs = Mobs::default();
        self.actors.clear();
        self.sticky.clear();
        self.t = 0;
        self.session = Some(Session::new(clock));
        let Some(c) = self.snapshot(host, player, "") else {
            self.session = None;
            LISTEN.store(false, Relaxed);
            return say(host, player, "Start in the Overworld, the Nether or the End.");
        };
        let path = self.path.clone();
        if let Some(s) = &mut self.session {
            s.set_check(c.clone());
            if let Err(e) = s.create(&path).and_then(|()| s.append(&path, &[Record::Check(&c)])) {
                self.session = None;
                LISTEN.store(false, Relaxed);
                return say(host, player, format!("The recording file could not be made ({e}), so nothing was started."));
            }
        }
        self.stale = [false; 3];
        self.plan();
        self.begin(host);
        say(host, player, "Recording. Die or /echo end to finish the run; the world then goes back to how it is now.");
    }
}

fn force(host: &mut dyn ServerHost, tickets: TicketController, (dim, x, z): (u8, i32, i32), on: bool) -> bool {
    host.level(DIMS[usize::from(dim).min(2)])
        .and_then(|l| l.chunk_ref(host, [x, z]))
        .is_some_and(|c| c.set_transient_forced(host, tickets, 1, on, false))
}

/// How long what run `run` drops here lies there for its copy alone: until that picks it up, if it soon does.
fn saved_for(host: &dyn ServerHost, s: &Session, run: u32, t: u32, pos: [f64; 3], stack: &ItemStack) -> u32 {
    let Some(echo) = s.echoes.iter().find(|e| e.number == run) else { return 0 };
    let from = echo.events.partition_point(|(at, _)| *at < t);
    echo.events[from..].iter().take_while(|(at, _)| *at <= t + SAVED).find_map(|(at, e)| match e {
        Event::Pick { pos: p, item, .. } if dist2(*p, pos) < 64.0
            && host.item_from_snbt(s.text(*item)).is_some_and(|i| same(&i, stack)) => Some(at - t + PATIENCE),
        _ => None,
    }).unwrap_or(0)
}

/// How many items like `stack` are in the container at `pos`.
fn held_in(host: &mut dyn ServerHost, level: LevelRef, pos: [i32; 3], stack: &ItemStack) -> u32 {
    let Some(items) = level.capability(host, &ITEMS, pos, None) else { return 0 };
    let what = ItemResource::of(stack);
    (0..items.size(host)).map(|i| if items.resource(host, i).as_ref() == Some(&what) { items.amount(host, i) } else { 0 }).sum()
}

/// Moves `stack` into or out of the container at `pos`, its slot first and then any other; how many were left over.
fn shift(host: &mut dyn ServerHost, level: LevelRef, pos: [i32; 3], slot: u16, stack: &ItemStack, put: bool) -> u32 {
    let count = stack.count();
    let Some(items) = level.capability(host, &ITEMS, pos, None) else { return count };
    let what = ItemResource::of(stack);
    host.transaction(|host, tx| {
        let first = if put { items.insert(host, tx, usize::from(slot), &what, count) } else { items.extract(host, tx, usize::from(slot), &what, count) };
        let rest = count.saturating_sub(first);
        let more = match (rest, put) {
            (0, _) => 0,
            (_, true) => items.insert_any(host, tx, &what, rest),
            (_, false) => items.extract_any(host, tx, &what, rest),
        };
        Ok::<_, ()>(rest.saturating_sub(more))
    }).unwrap_or(count)
}

fn profile_nbt(host: &dyn ServerHost, player: PlayerRef) -> Tag {
    let Some(p) = player.profile(host) else { return Tag::Compound(Compound::new()) };
    let id = [96, 64, 32, 0].map(|s| (p.uuid >> s) as u32 as i32).to_vec();
    let properties = p.properties.iter().map(|q| {
        let mut e = vec![("name", tag_string(&q.name)), ("value", tag_string(&q.value))];
        e.extend(q.signature.as_deref().map(|s| ("signature", tag_string(s))));
        Tag::compound(e)
    }).collect();
    Tag::compound([("id", Tag::IntArray(id)), ("name", tag_string(&p.name)), ("properties", Tag::List(properties))])
}

fn body_nbt(profile: &Tag, number: u32) -> Compound {
    [
        ("profile", profile.clone()),
        ("CustomName", tag_string(&format!("Echo {number}"))),
        ("hide_description", Tag::Byte(1)),
        ("immovable", Tag::Byte(1)),
        ("Invulnerable", Tag::Byte(1)),
        ("NoGravity", Tag::Byte(1)),
        ("Silent", Tag::Byte(1)),
        ("Team", tag_string("echoes")),
        ("Tags", Tag::List(vec![tag_string(TAG)])),
    ].into_iter().map(|(k, v)| (k.into(), v)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mod_api::prelude::ItemsHost;
    use mod_api::testing::FakeHost;

    fn stack(host: &mut FakeHost, id: &str, n: u32) -> ItemStack {
        let id = Identifier::parse(id).unwrap();
        let known = ["minecraft:bread", "minecraft:coal", "minecraft:iron_ingot"];
        host.registries.resolve_items(known.map(|k| Identifier::parse(k).unwrap())).unwrap();
        ItemStack::new(host.item_key(&id).unwrap(), n).unwrap()
    }
    const AT: Store = Store::Block { dim: 0, pos: [0, 64, 0] };

    #[test]
    fn only_what_the_player_moved_is_recorded() {
        let mut host = FakeHost::new();
        let bread5 = stack(&mut host, "minecraft:bread", 5);
        let bread2 = stack(&mut host, "minecraft:bread", 2);
        let coal = stack(&mut host, "minecraft:coal", 8);
        // Five bread go in while a hopper brings coal.
        let old = [(AT, 0, None), (AT, 1, None)];
        let new = [(AT, 0, Some(bread5.clone())), (AT, 1, Some(coal.clone()))];
        let out = transfers(&old, &new, &[bread5.clone(), coal.clone()], &[coal.clone()], &[]);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].1, out[0].2.count(), out[0].3), (0, 5, true));
        // Two are thrown straight out of the chest: taken, though they never reached the inventory.
        let after = [(AT, 0, Some(stack(&mut host, "minecraft:bread", 3))), (AT, 1, None)];
        let before = [(AT, 0, Some(bread5)), (AT, 1, None)];
        let out = transfers(&before, &after, &[], &[], &[bread2]);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].1, out[0].2.count(), out[0].3), (0, 2, false));
    }

    #[test]
    fn a_copy_fills_and_empties_a_chest_and_says_what_did_not_fit() {
        let mut host = FakeHost::new();
        let level = host.level.level();
        host.level.block_entity([0, 64, 0]).with_items(2);
        let iron = stack(&mut host, "minecraft:iron_ingot", 40);
        assert_eq!(shift(&mut host, level, [0, 64, 0], 1, &iron, true), 0);
        assert_eq!(host.level.block_entity([0, 64, 0]).items.as_ref().unwrap().slots[1].as_ref().unwrap().count(), 40);
        assert_eq!(shift(&mut host, level, [0, 64, 0], 1, &iron, true), 0, "what is over goes to another slot");
        assert_eq!(shift(&mut host, level, [0, 64, 0], 0, &iron, false), 0, "and is taken from any");
        assert_eq!(shift(&mut host, level, [9, 64, 9], 0, &iron, true), 40, "no chest there");
    }

    #[test]
    fn dropped_things_scatter() {
        let all: Vec<_> = (0..40).map(|i| scatter(500, i)).collect();
        assert!(all.iter().all(|v| v[0].hypot(v[2]) <= 0.5 && v[1] == 0.2));
        let share = |f: fn(&[f64; 3]) -> bool| all.iter().filter(|v| f(v)).count();
        assert!((8..=32).contains(&share(|v| v[0] > 0.0)) && (8..=32).contains(&share(|v| v[2] > 0.0)));
    }

    #[test]
    fn nbt_survives_the_file() {
        let t = Tag::compound([
            ("a", Tag::Byte(-3)), ("b", doubles([1.5, -2.0, 0.0])), ("c", tag_string("hi")),
            ("d", Tag::IntArray(vec![1, -2])), ("e", Tag::List(vec![Tag::compound([("x", Tag::Long(9))])])),
        ]);
        let mut o = Out::default();
        put_nbt(&mut o, &t);
        assert_eq!(take_nbt(&mut In(&o.0), 0), Some(t));
        assert_eq!(take_nbt(&mut In(&o.0[..9]), 0), None);
    }

    #[test]
    fn the_first_thing_done_starts_the_clock() {
        let mut s = State { phase: Phase::Play { moving: false }, run: Echo { start: 101, ..Echo::default() }, t: 100, ..State::default() };
        s.record_event(Event::Swing);
        assert_eq!(s.phase, Phase::Play { moving: true });
        assert_eq!(s.run.events, [(101, Event::Swing)]);
    }

    #[test]
    fn a_copy_is_picked_up_where_it_stood() {
        let wear = |t, item| (t, Event::Equip { slot: 4, item });
        let echo = Echo { number: 1, start: 1, events: vec![wear(1, 3), wear(9, 5), (9, Event::Swing), wear(10, 7)], ..Echo::default() };
        let a = Actor::at(&echo, 9);
        assert_eq!((a.next, a.gear[4]), (3, 5));
        assert_eq!(Actor::at(&echo, 0).next, 0);
    }
    #[test]
    fn each_copy_acts_on_its_own_ticks_only_once() {
        let mut host = FakeHost::new();
        let mut session = Session::new(1);
        let put = |t| (t, Event::Block { dim: 0, pos: [t as i32, 64, 0], state: 0 });
        session.echoes.push(Echo { number: 1, start: 1, events: vec![put(1), put(3)], ..Echo::default() });
        session.echoes.push(Echo { number: 2, start: 3, events: vec![put(3)], ..Echo::default() });
        let mut s = State { session: Some(session), phase: Phase::Play { moving: true }, ..State::default() };
        s.actors = vec![Actor::default(), Actor::default()];
        s.advance(&mut host);
        assert_eq!(s.queues[0].len(), 1);
        s.advance(&mut host);
        assert_eq!(s.queues[0].len(), 1);
        s.advance(&mut host);
        assert_eq!(s.queues[0].len(), 3);
        s.advance(&mut host);
        assert_eq!(s.queues[0].len(), 3);
    }
}
