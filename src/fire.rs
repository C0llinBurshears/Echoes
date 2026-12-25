//! Fire rolls dice on every tick, so a recorded one doesn't get to: while an earlier run has seen how it went, it
//! stands still and the recording spreads it. A fire nobody has seen burns as fires do, and is recorded.
use crate::model::{Echo, Event};
use std::collections::{HashMap, HashSet};

pub type Spot = (u8, [i32; 3]);

/// A fire ticks every 30 to 39 game ticks.
const BEAT: u32 = 30;
const SLACK: u32 = 15;

#[derive(Default)]
pub struct Fires {
    /// When which run saw the fire at a place burn: run, from, until.
    seen: HashMap<Spot, Vec<(u32, u32, u32)>>,
    /// The run a fire is of this time round, by whoever lit it or got involved with it. What earlier runs saw
    /// there no longer counts.
    owner: HashMap<Spot, u32>,
    /// What this run sees: from, until.
    watch: HashMap<Spot, (u32, u32)>,
    done: Vec<(Spot, u32, u32)>,
    /// The fire whose tick it is.
    burner: Option<(u32, Spot)>,
    /// Where the player changed blocks, in cubes of four: lava there may light what it didn't before.
    worked: HashSet<Spot>,
}

impl Fires {
    pub fn plan(echoes: &[Echo]) -> Self {
        let mut f = Self::default();
        for e in echoes {
            for (t, event) in &e.events {
                if let Event::Watch { dim, pos, until } = event {
                    f.seen.entry((*dim, *pos)).or_default().push((e.number, *t, *until));
                }
            }
        }
        f
    }
    /// Until when it is known how the fire at `spot` burns, if it is at `t`.
    fn known(&self, spot: Spot, t: u32) -> Option<u32> {
        let owner = self.owner.get(&spot).copied().unwrap_or(0);
        self.seen.get(&spot)?.iter().filter(|(run, from, until)| *run >= owner && (*from..=*until).contains(&t)).map(|s| s.2).max()
    }
    /// A fire's tick. How long it is to wait instead, when its burning is in a recording; none when it burns.
    pub fn tick(&mut self, spot: Spot, t: u32) -> Option<i32> {
        if let Some(until) = self.known(spot, t) { return Some((until + 1 - t).min(BEAT) as i32) }
        self.burner = Some((t, spot));
        let fresh = (t.saturating_sub(BEAT + SLACK), t + BEAT);
        let w = self.watch.entry(spot).or_insert(fresh);
        if t <= w.1 + SLACK {
            w.1 = t + BEAT;
        } else {
            self.done.push((spot, w.0, w.1));
            *w = fresh;
        }
        None
    }
    /// Whose each fire is, to go back to.
    pub fn owners(&self) -> HashMap<Spot, u32> {
        self.owner.clone()
    }
    pub fn set_owners(&mut self, owners: HashMap<Spot, u32>) {
        self.owner = owners;
    }
    /// The fire behind a change at `spot`; the place itself for one lava lit.
    pub fn cause(&self, spot: Spot, t: u32) -> [i32; 3] {
        self.burner.filter(|(at, s)| *at == t && s.0 == spot.0).map_or(spot.1, |(_, s)| s.1)
    }
    pub fn lava(&mut self, spot: Spot, t: u32) {
        self.burner = Some((t, spot));
    }
    pub fn take(&mut self, spot: Spot, run: u32) {
        self.owner.insert(spot, run);
    }
    /// Whether what run `run` saw the fire at `spot` do still goes.
    pub fn follows(&self, spot: Spot, run: u32) -> bool {
        self.owner.get(&spot).is_none_or(|o| *o <= run)
    }
    /// The player changed a block: the fires that could reach it are on their own from now on. Which those are.
    pub fn stir(&mut self, (dim, [x, y, z]): Spot, t: u32, run: u32) -> Vec<[i32; 3]> {
        self.worked.insert((dim, [x >> 2, y >> 2, z >> 2]));
        let mut all = Vec::new();
        if self.seen.is_empty() { return all }
        for (dx, dz) in (-2..=2).flat_map(|dx| (-2..=2).map(move |dz| (dx, dz))) {
            for dy in -5..=2 {
                let at = [x + dx, y + dy, z + dz];
                if self.known((dim, at), t).is_some() {
                    self.take((dim, at), run);
                    all.push(at);
                }
            }
        }
        all
    }
    pub fn worked_near(&self, (dim, [x, y, z]): Spot) -> bool {
        (-1..=1).any(|dx| (-1..=1).any(|dy| (-1..=1).any(|dz| self.worked.contains(&(dim, [(x >> 2) + dx, (y >> 2) + dy, (z >> 2) + dz])))))
    }
    /// What this run saw, for the recording.
    pub fn finish(&mut self) -> Vec<(u32, Event)> {
        self.done.extend(self.watch.drain().map(|(s, w)| (s, w.0, w.1)));
        self.done.drain(..).map(|((dim, pos), from, until)| (from, Event::Watch { dim, pos, until })).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: Spot = (0, [1, 64, 1]);

    fn run(f: &mut Fires, number: u32) -> Echo {
        Echo { number, events: f.finish(), ..Echo::default() }
    }

    #[test]
    fn a_fire_burns_once_and_is_replayed_ever_after() {
        let mut f = Fires::default();
        for t in [100, 135, 170] { assert_eq!(f.tick(A, t), None) }
        assert_eq!((f.cause((0, [2, 64, 1]), 170), f.cause((0, [2, 64, 1]), 171)), ([1, 64, 1], [2, 64, 1]));
        let one = run(&mut f, 1);
        // Its ticks fall elsewhere the next time, and none of them counts.
        let mut f = Fires::plan(std::slice::from_ref(&one));
        for t in [92, 131, 168] { assert!(f.tick(A, t).is_some()) }
        assert_eq!(f.tick(A, 198), Some(3), "ready to go on where the recording ends");
        assert_eq!(f.tick(A, 201), None);
        // Another fire is not in it.
        assert_eq!(f.tick((0, [9, 64, 9]), 120), None);
        // The third run knows both parts.
        let two = run(&mut f, 2);
        let mut f = Fires::plan(&[one, two]);
        assert!([92, 150, 201, 231].into_iter().all(|t| f.tick(A, t).is_some()));
    }
    #[test]
    fn a_fire_the_player_got_involved_with_goes_its_own_way() {
        let mut f = Fires::default();
        for t in [100, 135, 170] { f.tick(A, t); }
        let one = run(&mut f, 1);
        let mut f = Fires::plan(std::slice::from_ref(&one));
        assert!(f.stir((0, [40, 64, 1]), 120, 2).is_empty(), "too far off");
        assert_eq!(f.stir((0, [2, 66, 1]), 120, 2), [[1, 64, 1]]);
        assert!(!f.follows(A, 1) && f.follows(A, 2));
        assert_eq!(f.tick(A, 131), None);
        assert!(f.worked_near((0, [4, 64, 3])) && !f.worked_near((0, [90, 64, 3])));
        // Run 3 follows run 2 there, once that has taken it.
        let two = run(&mut f, 2);
        let mut f = Fires::plan(&[one, two]);
        f.take(A, 2);
        assert!(f.tick(A, 140).is_some() && f.tick(A, 190).is_none());
    }
}
