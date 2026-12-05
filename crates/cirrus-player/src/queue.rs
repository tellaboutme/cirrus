//! Play queue: items in insertion order + a play order (a permutation when shuffled).

use cirrus_proto::{QueueView, Repeat, TrackRef};

#[derive(Debug, Default, Clone)]
pub struct Queue {
    items: Vec<TrackRef>,
    order: Vec<usize>,
    /// Index into `order`.
    pos: Option<usize>,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub context: String,
    rng: u64,
}

impl Queue {
    pub fn new() -> Self {
        Self { rng: seed(), ..Default::default() }
    }

    fn rand(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng.max(1);
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn shuffle_slice(&mut self, v: &mut [usize]) {
        for i in (1..v.len()).rev() {
            let j = (self.rand() % (i as u64 + 1)) as usize;
            v.swap(i, j);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Replaces the queue; `start` indexes `tracks`. With shuffle on, `start` plays first.
    pub fn replace(&mut self, tracks: Vec<TrackRef>, start: usize, context: String) {
        self.items = tracks;
        self.context = context;
        let start = start.min(self.items.len().saturating_sub(1));
        self.order = (0..self.items.len()).collect();
        self.pos = (!self.items.is_empty()).then_some(start);
        if self.shuffle {
            self.apply_shuffle();
        }
    }

    fn apply_shuffle(&mut self) {
        let cur = self.pos.map(|p| self.order[p]);
        let mut rest: Vec<usize> = (0..self.items.len()).filter(|i| Some(*i) != cur).collect();
        self.shuffle_slice(&mut rest);
        self.order = cur.into_iter().chain(rest).collect();
        self.pos = cur.map(|_| 0);
    }

    pub fn set_shuffle(&mut self, on: bool) {
        if on == self.shuffle {
            return;
        }
        self.shuffle = on;
        if on {
            self.apply_shuffle();
        } else {
            let cur = self.pos.map(|p| self.order[p]);
            self.order = (0..self.items.len()).collect();
            self.pos = cur;
        }
    }

    pub fn current(&self) -> Option<&TrackRef> {
        self.pos.map(|p| &self.items[self.order[p]])
    }

    pub fn position(&self) -> Option<usize> {
        self.pos
    }

    /// Next track. `auto` = the previous one ended by itself (repeat-one applies only then).
    pub fn advance(&mut self, auto: bool) -> Option<&TrackRef> {
        let p = self.pos?;
        if auto && self.repeat == Repeat::One {
            return self.current();
        }
        if p + 1 < self.order.len() {
            self.pos = Some(p + 1);
        } else if self.repeat != Repeat::Off && !self.order.is_empty() {
            if self.shuffle {
                self.shuffle_slice_all();
            }
            self.pos = Some(0);
        } else {
            return None;
        }
        self.current()
    }

    fn shuffle_slice_all(&mut self) {
        let mut o = std::mem::take(&mut self.order);
        self.shuffle_slice(&mut o);
        self.order = o;
    }

    pub fn back(&mut self) -> Option<&TrackRef> {
        let p = self.pos?;
        self.pos = Some(if p > 0 {
            p - 1
        } else if self.repeat == Repeat::All {
            self.order.len() - 1
        } else {
            0
        });
        self.current()
    }

    pub fn jump(&mut self, order_index: usize) -> Option<&TrackRef> {
        if order_index < self.order.len() {
            self.pos = Some(order_index);
        }
        self.current()
    }

    /// Whether playback would stop after the current track (used for autoplay).
    pub fn at_end(&self) -> bool {
        self.repeat == Repeat::Off && self.pos.is_none_or(|p| p + 1 >= self.order.len())
    }

    pub fn play_next(&mut self, tracks: Vec<TrackRef>) {
        let at = self.pos.map_or(self.order.len(), |p| p + 1);
        let base = self.items.len();
        let n = tracks.len();
        self.items.extend(tracks);
        self.order.splice(at..at, base..base + n);
        if self.pos.is_none() && n > 0 {
            self.pos = Some(at);
        }
    }

    pub fn enqueue(&mut self, tracks: Vec<TrackRef>) {
        let base = self.items.len();
        let n = tracks.len();
        self.items.extend(tracks);
        self.order.extend(base..base + n);
        if self.pos.is_none() && n > 0 {
            self.pos = Some(base);
        }
    }

    pub fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.items.iter().map(|t| t.id)
    }

    /// The track after the current one in play order (no wrap).
    pub fn peek_next(&self) -> Option<&TrackRef> {
        let p = self.pos?;
        self.order.get(p + 1).and_then(|&i| self.items.get(i))
    }

    /// Current place in play order and the queue length.
    pub fn place(&self) -> Option<(usize, usize)> {
        self.pos.map(|p| (p, self.order.len()))
    }

    pub fn view(&self) -> QueueView {
        QueueView {
            tracks: self.order.iter().map(|&i| self.items[i].clone()).collect(),
            current: self.pos,
            context: self.context.clone(),
        }
    }

    /// Restores from a saved view (play order becomes the new insertion order).
    pub fn restore(&mut self, v: QueueView, shuffle: bool, repeat: Repeat) {
        self.items = v.tracks;
        self.order = (0..self.items.len()).collect();
        self.pos = v.current.filter(|p| *p < self.items.len());
        self.context = v.context;
        self.shuffle = shuffle;
        self.repeat = repeat;
    }
}

fn seed() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(42) | 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: u64) -> TrackRef {
        TrackRef { id, title: format!("t{id}"), artist: String::new(), artwork: String::new(), duration_ms: 1000, permalink_url: String::new() }
    }
    fn ts(n: u64) -> Vec<TrackRef> {
        (0..n).map(t).collect()
    }

    #[test]
    fn linear_play_and_end() {
        let mut q = Queue::new();
        q.replace(ts(3), 1, "x".into());
        assert_eq!(q.current().unwrap().id, 1);
        assert_eq!(q.advance(true).unwrap().id, 2);
        assert!(q.at_end());
        assert!(q.advance(true).is_none());
        assert_eq!(q.back().unwrap().id, 1);
    }

    #[test]
    fn repeat_modes() {
        let mut q = Queue::new();
        q.replace(ts(2), 1, String::new());
        q.repeat = Repeat::One;
        assert_eq!(q.advance(true).unwrap().id, 1);
        assert_eq!(q.advance(false).unwrap().id, 0, "manual next with repeat-one wraps like repeat-all");
        q.repeat = Repeat::All;
        assert_eq!(q.back().unwrap().id, 1);
        q.repeat = Repeat::Off;
        assert!(q.advance(false).is_none());
    }

    #[test]
    fn shuffle_keeps_current_and_is_permutation() {
        let mut q = Queue::new();
        q.replace(ts(50), 7, String::new());
        q.set_shuffle(true);
        assert_eq!(q.current().unwrap().id, 7);
        let mut ids: Vec<u64> = q.view().tracks.iter().map(|t| t.id).collect();
        assert_ne!(ids, (0..50).collect::<Vec<_>>());
        ids.sort();
        assert_eq!(ids, (0..50).collect::<Vec<_>>());
        q.advance(false);
        let cur = q.current().unwrap().id;
        q.set_shuffle(false);
        assert_eq!(q.current().unwrap().id, cur);
        assert_eq!(q.view().current, Some(cur as usize));
    }

    #[test]
    fn play_next_and_enqueue() {
        let mut q = Queue::new();
        q.replace(ts(3), 0, String::new());
        q.play_next(vec![t(10), t(11)]);
        q.enqueue(vec![t(20)]);
        let ids: Vec<u64> = q.view().tracks.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![0, 10, 11, 1, 2, 20]);
        let mut e = Queue::new();
        e.enqueue(vec![t(5)]);
        assert_eq!(e.current().unwrap().id, 5);
    }
}
