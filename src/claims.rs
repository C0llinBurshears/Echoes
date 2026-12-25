//! Which run has the last word. Runs don't wait for each other: a newer one may get to a block or a chest before an
//! older one does. What the older one then does there no longer changes the world, though it keeps all it came for.
use std::collections::HashMap;

pub type Spot = (u8, [i32; 3]);
/// The player's ender chest, which is nowhere.
pub const ENDER: Spot = (u8::MAX, [0; 3]);

/// `K` is a kind of item.
#[derive(Clone)]
pub struct Claims<K> {
    blocks: HashMap<Spot, u32>,
    /// What each run has put into a container and nobody has taken out since.
    stock: HashMap<Spot, Vec<(K, u32, u32)>>,
}
impl<K> Default for Claims<K> {
    fn default() -> Self {
        Self { blocks: HashMap::new(), stock: HashMap::new() }
    }
}

impl<K: PartialEq> Claims<K> {
    /// Run `run` does something to the block at `spot`; false when a newer run already has.
    pub fn claim(&mut self, spot: Spot, run: u32) -> bool {
        let owner = self.blocks.entry(spot).or_insert(run);
        if *owner > run { return false }
        *owner = run;
        true
    }
    pub fn put(&mut self, spot: Spot, kind: K, run: u32, n: u32) {
        let stock = self.stock.entry(spot).or_default();
        match stock.iter_mut().find(|s| s.1 == run && s.0 == kind) {
            Some(s) => s.2 += n,
            None => stock.push((kind, run, n)),
        }
    }
    /// A run takes its own things first, then those of the runs before it, the newest first. The rest was there already.
    pub fn take(&mut self, spot: Spot, kind: &K, run: u32, mut n: u32) {
        let Some(stock) = self.stock.get_mut(&spot) else { return };
        stock.sort_by_key(|s| std::cmp::Reverse(s.1));
        for s in stock.iter_mut().filter(|s| s.1 <= run && s.0 == *kind) {
            let k = s.2.min(n);
            s.2 -= k;
            n -= k;
        }
        stock.retain(|s| s.2 > 0);
    }
    /// How many of `have` are there for run `run` to take: not what newer runs put in.
    pub fn free(&self, spot: Spot, kind: &K, run: u32, have: u32) -> u32 {
        let newer: u32 = self.stock.get(&spot).map_or(0, |s| s.iter().filter(|s| s.1 > run && s.0 == *kind).map(|s| s.2).sum());
        have.saturating_sub(newer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: Spot = (0, [1, 64, 1]);

    #[test]
    fn the_newest_run_has_the_last_word_on_a_block() {
        let mut c = Claims::<&str>::default();
        // Run 2 puts a table there at 0:45, so run 1 doesn't break it at 1:00.
        assert!(c.claim(A, 2) && !c.claim(A, 1));
        assert!(c.claim((0, [2, 64, 1]), 1), "only that very block");
        assert!(c.claim(A, 2) && c.claim(A, 3) && !c.claim(A, 2));
    }
    #[test]
    fn an_older_run_never_takes_what_a_newer_one_brought() {
        let mut c = Claims::default();
        c.put(A, "iron", 3, 5);
        // Run 5 takes those before run 4 gets there, and leaves 8 of its own.
        c.take(A, &"iron", 5, 5);
        c.put(A, "iron", 5, 8);
        assert_eq!(c.free(A, &"iron", 4, 8), 0);
        assert_eq!(c.free(A, &"iron", 5, 8), 8);
        assert_eq!(c.free(A, &"gold", 4, 3), 3);
        // Two that were always in it are anybody's.
        assert_eq!(c.free(A, &"iron", 4, 10), 2);
        c.take(A, &"iron", 6, 8);
        assert_eq!(c.free(A, &"iron", 4, 2), 2);
    }
}
