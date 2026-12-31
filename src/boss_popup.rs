//! Desktop popup edge detection; independent of Tauri and the current target mode.
use std::collections::HashSet;

#[derive(Default)]
pub struct BossPopup {
    seen: HashSet<(i64, i32)>,
}

impl BossPopup {
    /// Observe even when disabled/visible: hiding or enabling later must not
    /// replay a boss that was already detected. A new encounter can reuse an ID.
    pub fn observe(&mut self, keys: &[(i64, i32)], enabled: bool, hidden: bool) -> bool {
        let fresh = self.observe_new(keys);
        enabled && hidden && !fresh.is_empty()
    }

    /// The keys in keys that were not current on the previous call, for
    /// logging. Same bookkeeping as observe: every current key counts as
    /// seen afterwards, whether or not the popup fired.
    pub fn observe_new(&mut self, keys: &[(i64, i32)]) -> Vec<(i64, i32)> {
        let current: HashSet<_> = keys.iter().copied().collect();
        let mut fresh: Vec<_> = current.difference(&self.seen).copied().collect();
        fresh.sort_unstable();
        self.seen = current;
        fresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn once_per_boss_not_per_snapshot_or_hide() {
        let mut gate = BossPopup::default();
        assert!(gate.observe(&[(10, 1)], true, true));
        assert!(!gate.observe(&[(10, 1)], true, true));
        assert!(!gate.observe(&[(10, 1)], true, false));
        assert!(!gate.observe(&[(10, 1)], true, true));
        assert!(gate.observe(&[(10, 1), (10, 2)], true, true));
        assert!(!gate.observe(&[(10, 1), (10, 2)], true, true));
    }

    #[test]
    fn visible_or_disabled_detections_are_not_replayed() {
        let mut gate = BossPopup::default();
        assert!(!gate.observe(&[(10, 1)], false, true));
        assert!(!gate.observe(&[(10, 1)], true, true));
        assert!(!gate.observe(&[(10, 2)], true, false));
        assert!(!gate.observe(&[(10, 2)], true, true));
        assert!(!gate.observe(&[], true, true));
        assert!(gate.observe(&[(20, 1)], true, true));
    }

    #[test]
    fn new_keys_are_reported_once_even_when_skipped() {
        let mut gate = BossPopup::default();
        assert_eq!(gate.observe_new(&[(10, 2), (10, 1), (10, 1)]), vec![(10, 1), (10, 2)]);
        assert!(gate.observe_new(&[(10, 1), (10, 2)]).is_empty());
        // Skipped while visible, then hidden: not new again.
        assert!(!gate.observe(&[(10, 1)], true, false));
        assert!(gate.observe_new(&[(10, 1)]).is_empty());
        assert_eq!(gate.observe_new(&[(10, 1), (10, 3)]), vec![(10, 3)]);
        assert!(gate.observe_new(&[]).is_empty());
        assert_eq!(gate.observe_new(&[(10, 3)]), vec![(10, 3)]);
    }
}
