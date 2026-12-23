//! Keeps track of which things belong to the same set.

use std::collections::HashMap;

#[derive(Default)]
pub struct Union(HashMap<usize, usize>);

impl Union {
    pub fn find(&mut self, x: usize) -> usize {
        let p = *self.0.get(&x).unwrap_or(&x);
        if p == x {
            return x;
        }
        let r = self.find(p);
        self.0.insert(x, r);
        r
    }
    /// Put `a`'s set into `b`'s; `b`'s representative stays.
    pub fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0.insert(a, b);
        }
    }
    /// The sets with more than one of `ids`, in the order they first appear, each with its representative.
    pub fn groups(&mut self, ids: &[usize]) -> Vec<(usize, Vec<usize>)> {
        let mut at = HashMap::new();
        let mut out: Vec<(usize, Vec<usize>)> = vec![];
        for id in ids {
            let r = self.find(*id);
            let n = *at.entry(r).or_insert_with(|| {
                out.push((r, vec![]));
                out.len() - 1
            });
            out[n].1.push(*id);
        }
        out.retain(|g| g.1.len() > 1);
        out
    }
}
