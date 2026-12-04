//! Faults the CPU painter can be told to have, to try how mPDF recovers from them.
//!
//! `PDFCRAFT_SOFTWARE_FAULT` names one: `probe`, `present`, `present-twice` or `panic`. Only for
//! testing: a painter told to fail behaves as if Windows had refused it.
//!
//! A fault that hits a frame can wait: `<fault>@<seconds>` (for example `present-twice@20`) arms it
//! on the first present (or, for `panic`, the first frame) at least that many whole seconds after
//! the painter started, so there is time to open and edit documents first. Presents before that
//! don't count. `probe` runs before anything is shown and takes no delay. A value that isn't one
//! of these is reported in the log and gives no fault.

use std::time::{Duration, Instant};

/// The environment variable that names a fault.
pub(crate) const VAR: &str = "PDFCRAFT_SOFTWARE_FAULT";

/// The longest delay a fault takes: a day.
const MAX_DELAY_SECS: u64 = 24 * 60 * 60;

/// What fails on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Kind {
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

/// A fault the painter has on purpose: what fails, and from when.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Fault {
    pub kind: Kind,
    /// How long after the painter started the fault is armed; `None` from the start.
    pub after: Option<Duration>,
}

impl Fault {
    /// No fault.
    pub(crate) const NONE: Self = Self { kind: Kind::None, after: None };

    /// The fault `value` names, ignoring case and surrounding spaces; an error says what is wrong
    /// with a value that names none. An empty value is no fault.
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        let value = value.trim().to_ascii_lowercase();
        if value.is_empty() {
            return Ok(Self::NONE);
        }
        let (name, after) = match value.split_once('@') {
            Some((name, seconds)) => (name, Some(delay(seconds)?)),
            None => (value.as_str(), None),
        };
        let kind = match name {
            "probe" => Kind::Probe,
            "present" => Kind::Present,
            "present-twice" => Kind::PresentTwice,
            "panic" => Kind::Panic,
            _ => return Err(format!("unknown fault {name:?}; known: probe, present, present-twice, panic")),
        };
        if kind == Kind::Probe && after.is_some() {
            return Err("probe runs before the window is shown and takes no delay".to_owned());
        }
        Ok(Self { kind, after })
    }

    /// The fault `value` names; no fault for none, or for a value [`Self::parse`] refuses.
    #[cfg(test)]
    pub(crate) fn from_env(value: Option<&str>) -> Self {
        value.map_or(Ok(Self::NONE), Self::parse).unwrap_or(Self::NONE)
    }

    /// The fault `PDFCRAFT_SOFTWARE_FAULT` names in this process's environment. A value that names
    /// none is reported and gives no fault.
    pub(crate) fn from_process() -> Self {
        let Ok(value) = std::env::var(VAR) else { return Self::NONE };
        match Self::parse(&value) {
            Ok(fault) => {
                if fault.kind != Kind::None {
                    log::warn!("{VAR} makes the CPU painter fail on purpose: {fault:?}");
                }
                fault
            }
            Err(e) => {
                log::warn!("{VAR}={value:?} names no fault ({e}); the painter has none");
                Self::NONE
            }
        }
    }
}

/// The delay after `@`: whole seconds, digits only, at most a day.
fn delay(seconds: &str) -> Result<Duration, String> {
    let wrong = || format!("the delay after @ is whole seconds from 0 to {MAX_DELAY_SECS}, not {seconds:?}");
    if seconds.is_empty() || !seconds.bytes().all(|b| b.is_ascii_digit()) {
        return Err(wrong());
    }
    match seconds.parse::<u64>() {
        Ok(n) if n <= MAX_DELAY_SECS => Ok(Duration::from_secs(n)),
        _ => Err(wrong()),
    }
}

/// When a painter with a [`Fault`] fails: counts what it tried once the fault is armed.
#[derive(Debug)]
pub(crate) struct Schedule {
    fault: Fault,
    /// When the painter started; the fault's delay counts from here.
    start: Instant,
    /// The delay is over: presents count from here on.
    armed: bool,
    /// Presents tried since the fault was armed.
    presents: u32,
    /// Presents tried since the presenter was last recreated, after the fault was armed.
    presents_since_recreate: u32,
    /// Recreates since the fault was armed.
    recreates: u32,
    panicked: bool,
}

impl Default for Schedule {
    fn default() -> Self {
        Self::new(Fault::NONE)
    }
}

impl Schedule {
    pub(crate) fn new(fault: Fault) -> Self {
        Self::new_at(fault, Instant::now())
    }

    /// As [`Self::new`], with the painter started at `start`.
    pub(crate) fn new_at(fault: Fault, start: Instant) -> Self {
        Self { fault, start, armed: false, presents: 0, presents_since_recreate: 0, recreates: 0, panicked: false }
    }

    /// Whether the fault is armed at `now`; once armed, it stays.
    fn arm(&mut self, now: Instant) -> bool {
        if !self.armed {
            self.armed = self.fault.after.is_none_or(|after| now.saturating_duration_since(self.start) >= after);
        }
        self.armed
    }

    /// Whether the probe fails.
    pub(crate) fn probe_fails(&self) -> bool {
        self.fault.kind == Kind::Probe
    }

    /// Whether the frame about to be painted panics: only the first, with [`Kind::Panic`].
    pub(crate) fn panics(&mut self) -> bool {
        self.panics_at(Instant::now())
    }

    /// As [`Self::panics`], at `now`.
    pub(crate) fn panics_at(&mut self, now: Instant) -> bool {
        self.fault.kind == Kind::Panic && self.arm(now) && !core::mem::replace(&mut self.panicked, true)
    }

    /// Whether the present about to be tried fails. Counts it.
    pub(crate) fn present_fails(&mut self) -> bool {
        self.present_fails_at(Instant::now())
    }

    /// As [`Self::present_fails`], at `now`. A present before the fault is armed is not counted.
    pub(crate) fn present_fails_at(&mut self, now: Instant) -> bool {
        if !self.arm(now) {
            return false;
        }
        self.presents = self.presents.saturating_add(1);
        self.presents_since_recreate = self.presents_since_recreate.saturating_add(1);
        match self.fault.kind {
            Kind::Present => self.presents == 1,
            Kind::PresentTwice => self.presents == 1 || (self.recreates == 1 && self.presents_since_recreate == 1),
            Kind::None | Kind::Probe | Kind::Panic => false,
        }
    }

    /// The presenter was recreated; counted once the fault is armed.
    pub(crate) fn recreated(&mut self) {
        if self.armed {
            self.recreates = self.recreates.saturating_add(1);
            self.presents_since_recreate = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Fault, Kind, Schedule};

    fn now(kind: Kind) -> Fault {
        Fault { kind, after: None }
    }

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
        assert_eq!(failures(now(Kind::None), 3, &[1]), [false, false, false]);
        assert_eq!(failures(now(Kind::Probe), 3, &[1]), [false, false, false]);
        assert_eq!(failures(now(Kind::Present), 3, &[1]), [true, false, false]);
        assert_eq!(failures(now(Kind::PresentTwice), 4, &[1]), [true, true, false, false]);
        assert_eq!(failures(now(Kind::PresentTwice), 4, &[1, 3]), [true, true, false, false], "only the first recreate fails again");
        assert_eq!(failures(now(Kind::PresentTwice), 3, &[]), [true, false, false]);
    }

    #[test]
    fn the_probe_and_panic_faults_hit_their_own_step() {
        assert!(Schedule::new(now(Kind::Probe)).probe_fails());
        assert!(!Schedule::new(now(Kind::Present)).probe_fails());
        let mut panic = Schedule::new(now(Kind::Panic));
        assert!(panic.panics());
        assert!(!panic.panics(), "only the first frame panics");
        assert!(!panic.present_fails());
        assert!(!Schedule::new(Fault::NONE).panics());
    }

    #[test]
    fn a_delayed_fault_arms_on_the_first_present_after_its_delay() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let fault = Fault { kind: Kind::PresentTwice, after: Some(Duration::from_secs(20)) };
        let mut schedule = Schedule::new_at(fault, start);
        assert!(!schedule.present_fails_at(at(1)));
        // A recreate before the fault is armed doesn't count as the first one.
        schedule.recreated();
        assert!(!schedule.present_fails_at(at(19)));
        assert!(schedule.present_fails_at(at(20)), "armed at the delay");
        schedule.recreated();
        assert!(schedule.present_fails_at(at(21)), "the first present after the first recreate");
        assert!(!schedule.present_fails_at(at(22)));
        assert!(!schedule.present_fails_at(at(5)), "armed stays armed; the fault was spent");

        let mut panic = Schedule::new_at(Fault { kind: Kind::Panic, after: Some(Duration::from_secs(3)) }, start);
        assert!(!panic.panics_at(at(2)));
        assert!(panic.panics_at(at(3)));
        assert!(!panic.panics_at(at(4)));
    }

    #[test]
    fn the_fault_switch_names_its_faults_and_ignores_the_rest() {
        assert_eq!(Fault::from_env(Some("probe")), now(Kind::Probe));
        assert_eq!(Fault::from_env(Some("present")), now(Kind::Present));
        assert_eq!(Fault::from_env(Some(" Present-Twice ")), now(Kind::PresentTwice));
        assert_eq!(Fault::from_env(Some("panic")), now(Kind::Panic));
        for v in [None, Some(""), Some("1"), Some("crash")] {
            assert_eq!(Fault::from_env(v), Fault::NONE, "{v:?}");
        }
    }

    #[test]
    fn a_fault_delay_is_parsed_strictly() {
        let after = |kind, s| Ok(Fault { kind, after: Some(Duration::from_secs(s)) });
        assert_eq!(Fault::parse("present-twice@20"), after(Kind::PresentTwice, 20));
        assert_eq!(Fault::parse(" Panic@0 "), after(Kind::Panic, 0));
        assert_eq!(Fault::parse("present@86400"), after(Kind::Present, 86_400));
        assert_eq!(Fault::parse(""), Ok(Fault::NONE));
        for bad in [
            "present@",
            "present@-1",
            "present@+5",
            "present@1.5",
            "present@ 5",
            "present@86401",
            "present@99999999999999999999",
            "present@5@6",
            "probe@5",
            "crash@5",
            "@5",
        ] {
            assert!(Fault::parse(bad).is_err(), "{bad}");
            assert_eq!(Fault::from_env(Some(bad)), Fault::NONE, "a bad value gives no fault: {bad}");
        }
    }
}
