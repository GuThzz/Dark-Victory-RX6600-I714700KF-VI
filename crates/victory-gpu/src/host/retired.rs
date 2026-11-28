//! Keep replaced descriptor resources alive until their latest consumer may
//! have finished. Thousands of slots can refer to the same D3D12 object.

use std::collections::{BTreeSet, HashMap, hash_map::Entry};

pub(super) struct DescriptorRetirements<T> {
    resources: HashMap<usize, (u64, T)>,
    deadlines: BTreeSet<(u64, usize)>,
}

impl<T> DescriptorRetirements<T> {
    pub(super) fn new() -> Self {
        Self { resources: HashMap::new(), deadlines: BTreeSet::new() }
    }

    /// The returned reference can be released outside the retirement lock.
    /// Another reference to the same resource remains held through max(fence).
    pub(super) fn keep(&mut self, identity: usize, fence: u64, resource: T) -> Option<T> {
        match self.resources.entry(identity) {
            Entry::Vacant(entry) => {
                entry.insert((fence, resource));
                self.deadlines.insert((fence, identity));
                None
            }
            Entry::Occupied(mut entry) => {
                let last = &mut entry.get_mut().0;
                if fence > *last {
                    self.deadlines.remove(&(*last, identity));
                    self.deadlines.insert((fence, identity));
                    *last = fence;
                }
                Some(resource)
            }
        }
    }

    pub(super) fn release_through(&mut self, fence: u64) -> Vec<T> {
        let mut ready = Vec::new();
        while self.deadlines.first().is_some_and(|&(at, _)| at <= fence) {
            let (_, identity) = self.deadlines.pop_first().unwrap();
            ready.push(self.resources.remove(&identity).unwrap().1);
        }
        ready
    }

    #[cfg(feature = "diagnostics")]
    pub(super) fn usage(&self, started: u64) -> (usize, u64) {
        let age = self.deadlines.first().map_or(0, |&(at, _)| started.saturating_sub(at));
        (self.resources.len(), age)
    }
}

#[cfg(test)]
mod tests {
    use super::DescriptorRetirements;
    use std::sync::Arc;

    #[test]
    fn duplicate_views_hold_one_reference_until_the_latest_fence() {
        let mut retired = DescriptorRetirements::new();
        let first = Arc::new(9);
        let second = Arc::new(10);
        assert!(retired.keep(100, 5, Arc::clone(&first)).is_none());
        assert!(retired.keep(200, 6, Arc::clone(&second)).is_none());
        for fence in [5, 8, 7, 8] {
            drop(retired.keep(100, fence, Arc::clone(&first)).unwrap());
            assert_eq!(Arc::strong_count(&first), 2);
        }
        assert!(retired.release_through(5).is_empty());
        assert_eq!(retired.release_through(7), [second]);
        assert_eq!(retired.release_through(8), [first]);
        assert!(retired.release_through(u64::MAX).is_empty());
    }
}
