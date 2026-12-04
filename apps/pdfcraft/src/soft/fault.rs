//! Faults the CPU painter can be told to have, to try how mPDF recovers from them.
//!
//! `PDFCRAFT_SOFTWARE_FAULT` names one; any other value, or none, is no fault. Only for testing:
//! a painter told to fail behaves as if Windows had refused it.

/// The environment variable that names a fault.
pub(crate) const VAR: &str = "PDFCRAFT_SOFTWARE_FAULT";

/// A fault the painter has on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Fault {
    /// The painter works as it can.
    #[default]
    None,
    /// `probe` fails, so the window is never drawn on the processor (`probe`).
    Probe,
    /// The first present fails (`present`).
    Present,
    /// The first present fails, and the first one after the presenter is recreated
    /// (`present-twice`).
    PresentTwice,
    /// The first frame panics while it is painted (`panic`).
    Panic,
}

impl Fault {
    /// The fault `value` names, ignoring case and surrounding spaces.
    pub(crate) fn from_env(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("probe") => Self::Probe,
            Some("present") => Self::Present,
            Some("present-twice") => Self::PresentTwice,
            Some("panic") => Self::Panic,
            _ => Self::None,
        }
    }

    /// The fault `PDFCRAFT_SOFTWARE_FAULT` names in this process's environment.
    pub(crate) fn from_process() -> Self {
        let fault = Self::from_env(std::env::var(VAR).ok().as_deref());
        if fault != Self::None {
            log::warn!("{VAR} makes the CPU painter fail on purpose: {fault:?}");
        }
        fault
    }
}

/// When a painter with a [`Fault`] fails: counts what it tried.
#[derive(Debug, Default)]
pub(crate) struct Schedule {
    fault: Fault,
    /// Presents tried since the painter was made.
    presents: u32,
    /// Presents tried since the presenter was last recreated.
    presents_since_recreate: u32,
    recreates: u32,
    panicked: bool,
}

impl Schedule {
    pub(crate) fn new(fault: Fault) -> Self {
        Self { fault, ..Self::default() }
    }

    /// Whether the probe fails.
    pub(crate) fn probe_fails(&self) -> bool {
        self.fault == Fault::Probe
    }

    /// Whether the frame about to be painted panics: only the first, with [`Fault::Panic`].
    pub(crate) fn panics(&mut self) -> bool {
        self.fault == Fault::Panic && !core::mem::replace(&mut self.panicked, true)
    }

    /// Whether the present about to be tried fails. Counts it.
    pub(crate) fn present_fails(&mut self) -> bool {
        self.presents = self.presents.saturating_add(1);
        self.presents_since_recreate = self.presents_since_recreate.saturating_add(1);
        match self.fault {
            Fault::Present => self.presents == 1,
            Fault::PresentTwice => self.presents == 1 || (self.recreates == 1 && self.presents_since_recreate == 1),
            Fault::None | Fault::Probe | Fault::Panic => false,
        }
    }

    /// The presenter was recreated.
    pub(crate) fn recreated(&mut self) {
        self.recreates = self.recreates.saturating_add(1);
        self.presents_since_recreate = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::{Fault, Schedule};

    /// Which of `presents` presents fail, with a recreate before the presents `recreate_before`
    /// names (counted from 0).
    fn failures(fault: Fault, presents: usize, recreate_before: &[usize]) -> Vec<bool> {
        let mut schedule = Schedule::new(fault);
        (0..presents)
            .map(|i| {
                if recreate_before.contains(&i) {
                    schedule.recreated();
                }
                schedule.present_fails()
            })
            .collect()
    }

    #[test]
    fn a_present_fault_fails_once_and_present_twice_again_after_the_first_recreate() {
        assert_eq!(failures(Fault::None, 3, &[1]), [false, false, false]);
        assert_eq!(failures(Fault::Probe, 3, &[1]), [false, false, false]);
        assert_eq!(failures(Fault::Present, 3, &[1]), [true, false, false]);
        assert_eq!(failures(Fault::PresentTwice, 4, &[1]), [true, true, false, false]);
        assert_eq!(failures(Fault::PresentTwice, 4, &[1, 3]), [true, true, false, false], "only the first recreate fails again");
        assert_eq!(failures(Fault::PresentTwice, 3, &[]), [true, false, false]);
    }

    #[test]
    fn the_probe_and_panic_faults_hit_their_own_step() {
        assert!(Schedule::new(Fault::Probe).probe_fails());
        assert!(!Schedule::new(Fault::Present).probe_fails());
        let mut panic = Schedule::new(Fault::Panic);
        assert!(panic.panics());
        assert!(!panic.panics(), "only the first frame panics");
        assert!(!panic.present_fails());
        assert!(!Schedule::new(Fault::None).panics());
    }

    #[test]
    fn the_fault_switch_names_its_faults_and_ignores_the_rest() {
        assert_eq!(Fault::from_env(Some("probe")), Fault::Probe);
        assert_eq!(Fault::from_env(Some("present")), Fault::Present);
        assert_eq!(Fault::from_env(Some(" Present-Twice ")), Fault::PresentTwice);
        assert_eq!(Fault::from_env(Some("panic")), Fault::Panic);
        for v in [None, Some(""), Some("1"), Some("crash")] {
            assert_eq!(Fault::from_env(v), Fault::None, "{v:?}");
        }
    }
}
