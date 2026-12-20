/// Wake only as many workers as newly submitted reads can use. If a
/// staging stall was observed, the new heads can change which existing
/// reads fit, so preserve the broadcast in that case.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    None,
    One,
    Few(usize),
    All,
}

pub(super) fn new_reads(reads: usize, starved: bool) -> Action {
    match (reads, starved) {
        (0, _) => Action::None,
        (_, true) => Action::All,
        (1, false) => Action::One,
        (2..=3, false) => Action::Few(reads),
        _ => Action::All,
    }
}

#[cfg(test)]
mod tests {
    use super::{new_reads, Action};

    #[test]
    fn small_submissions_and_status_only_batches_avoid_a_broadcast() {
        assert_eq!(new_reads(0, false), Action::None);
        assert_eq!(new_reads(0, true), Action::None);
        assert_eq!(new_reads(1, false), Action::One);
        assert_eq!(new_reads(2, false), Action::Few(2));
        assert_eq!(new_reads(3, false), Action::Few(3));
        assert_eq!(new_reads(4, false), Action::All);
        assert_eq!(new_reads(usize::MAX, false), Action::All);
    }

    #[test]
    fn a_new_head_under_staging_pressure_rechecks_every_worker() {
        assert_eq!(new_reads(1, true), Action::All);
        assert_eq!(new_reads(2, true), Action::All);
    }
}
