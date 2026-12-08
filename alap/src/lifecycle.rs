// alap/src/lifecycle.rs — Application lifecycle contract for Alap.
//
// The lifecycle is an explicit state machine, not a set of if-guards that
// silently ignore an out-of-order call. Every transition is checked against
// the table below; an illegal request returns `LifecycleError` and runs
// neither app callbacks nor host notifications.
//
//   Created ──start──▶ Started ──pause──▶ Paused ──resume──▶ Resumed
//      │                 │                  │                  │
//      │                 └──────pause───────────────────────────┘
//      │                                    │                  │
//      └────────────dispose─────────────────┴──────dispose─────┘
//                                            ▼
//                                         Disposed (terminal)
//
// `Started` and `Resumed` are distinct states: the first foreground entry and
// a later return from background have different provenance, and a diagnostic
// should be able to tell them apart.
use serde::{Deserialize, Serialize};

/// The lifecycle state of an Alap application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LifecycleState {
    /// Constructed, not started. No init callback has run.
    Created,
    /// Foreground, active. Entered from `Created` via `start`.
    Started,
    /// Backgrounded, callbacks suspended but state retained.
    Paused,
    /// Foreground again after a pause. Entered from `Paused` via `resume`.
    Resumed,
    /// Terminal. Callbacks have run once and been cleared.
    Disposed,
}

impl LifecycleState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Started => "started",
            Self::Paused => "paused",
            Self::Resumed => "resumed",
            Self::Disposed => "disposed",
        }
    }

    /// Whether the app is in the foreground and may render/interact.
    pub fn is_foreground(self) -> bool {
        matches!(self, Self::Started | Self::Resumed)
    }

    /// Whether no further transition can succeed.
    pub fn is_terminal(self) -> bool {
        self == Self::Disposed
    }
}

impl std::fmt::Display for LifecycleState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A requested lifecycle transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LifecycleEvent {
    Start,
    Pause,
    Resume,
    Dispose,
}

impl LifecycleEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Dispose => "dispose",
        }
    }

    /// The destination state this event would produce, if it is legal from
    /// `from`. This is the single source of truth for the transition table.
    pub fn target_from(self, from: LifecycleState) -> Option<LifecycleState> {
        use LifecycleEvent as E;
        use LifecycleState as S;
        match (from, self) {
            (S::Created, E::Start) => Some(S::Started),
            (S::Started, E::Pause) => Some(S::Paused),
            (S::Paused, E::Resume) => Some(S::Resumed),
            (S::Resumed, E::Pause) => Some(S::Paused),
            (S::Created | S::Started | S::Paused | S::Resumed, E::Dispose) => Some(S::Disposed),
            _ => None,
        }
    }
}

impl std::fmt::Display for LifecycleEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A lifecycle request that the transition table does not allow.
///
/// The state is unchanged and no callback ran. The error keeps both the
/// offending state and the requested event so a host can log a precise line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifecycleError {
    pub from: LifecycleState,
    pub event: LifecycleEvent,
}

impl std::fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "illegal Alap lifecycle transition: {} from state '{}'",
            self.event, self.from
        )
    }
}

impl std::error::Error for LifecycleError {}

/// One applied transition, kept in the bounded history log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transition {
    /// Monotonic, 1-based sequence number within this `AppLifecycle`.
    pub sequence: u64,
    pub from: LifecycleState,
    pub event: LifecycleEvent,
    pub to: LifecycleState,
}

/// Provenance of the current state: which state, how many transitions led
/// here, and what the last one was. `sequence == 0` means "still `Created`".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifecycleSnapshot {
    pub state: LifecycleState,
    pub sequence: u64,
    pub last_transition: Option<Transition>,
}

/// Adapter boundary between the framework and the operating system.
///
/// `alap` never calls `nilrt`, `nilshell` or any other host crate itself. The
/// host implements this trait and attaches it to [`AppLifecycle`]; the
/// framework only reports what happened:
///
/// | Alap state          | host notification |
/// |---------------------|-------------------|
/// | `Started`, `Resumed`| [`HostRuntime::foreground`] |
/// | `Paused`            | [`HostRuntime::background`] |
/// | `Disposed`          | [`HostRuntime::exit`] |
///
/// Notifications run only after a legal transition, so a host that reacts by
/// suspending or exiting cannot be triggered by a rejected request.
pub trait HostRuntime: Send {
    fn foreground(&mut self) {}
    fn background(&mut self) {}
    fn exit(&mut self) {}
}

/// The default host: does nothing. Used by tests and by any embedding that has
/// no OS integration yet.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopHostRuntime;

impl HostRuntime for NoopHostRuntime {}

/// How many transitions [`AppLifecycle::history`] retains.
pub const HISTORY_CAPACITY: usize = 32;

type Hook = Box<dyn FnMut() + Send + 'static>;

pub struct AppLifecycle {
    state: LifecycleState,
    sequence: u64,
    history: Vec<Transition>,
    last_transition: Option<Transition>,
    init_hooks: Vec<Hook>,
    pause_hooks: Vec<Hook>,
    resume_hooks: Vec<Hook>,
    dispose_hooks: Vec<Hook>,
    host: Box<dyn HostRuntime + Send>,
}

impl Default for AppLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl AppLifecycle {
    pub fn new() -> Self {
        Self::with_host(NoopHostRuntime)
    }

    /// Build a lifecycle whose transitions are reported to `host`.
    pub fn with_host<H: HostRuntime + 'static>(host: H) -> Self {
        Self {
            state: LifecycleState::Created,
            sequence: 0,
            history: Vec::new(),
            last_transition: None,
            init_hooks: Vec::new(),
            pause_hooks: Vec::new(),
            resume_hooks: Vec::new(),
            dispose_hooks: Vec::new(),
            host: Box::new(host),
        }
    }

    pub fn state(&self) -> LifecycleState {
        self.state
    }

    /// Sequence number of the transition that produced the current state.
    pub fn state_sequence(&self) -> u64 {
        self.sequence
    }

    /// Bounded log of the most recent transitions, oldest first.
    pub fn history(&self) -> &[Transition] {
        &self.history
    }

    /// State plus provenance, for diagnostics and assertions.
    pub fn snapshot(&self) -> LifecycleSnapshot {
        LifecycleSnapshot {
            state: self.state,
            sequence: self.sequence,
            last_transition: self.last_transition,
        }
    }

    pub fn on_init<F: FnMut() + Send + 'static>(&mut self, f: F) {
        self.init_hooks.push(Box::new(f));
    }

    pub fn on_pause<F: FnMut() + Send + 'static>(&mut self, f: F) {
        self.pause_hooks.push(Box::new(f));
    }

    pub fn on_resume<F: FnMut() + Send + 'static>(&mut self, f: F) {
        self.resume_hooks.push(Box::new(f));
    }

    pub fn on_dispose<F: FnMut() + Send + 'static>(&mut self, f: F) {
        self.dispose_hooks.push(Box::new(f));
    }

    /// `Created → Started`. Runs `on_init` callbacks once.
    pub fn start(&mut self) -> Result<Transition, LifecycleError> {
        self.apply(LifecycleEvent::Start)
    }

    /// `Started|Resumed → Paused`. Runs `on_pause` callbacks.
    pub fn pause(&mut self) -> Result<Transition, LifecycleError> {
        self.apply(LifecycleEvent::Pause)
    }

    /// `Paused → Resumed`. Runs `on_resume` callbacks.
    pub fn resume(&mut self) -> Result<Transition, LifecycleError> {
        self.apply(LifecycleEvent::Resume)
    }

    /// `Created|Started|Paused|Resumed → Disposed`. Runs `on_dispose` callbacks
    /// once, then clears every callback. A second dispose is an error and runs
    /// nothing.
    pub fn dispose(&mut self) -> Result<Transition, LifecycleError> {
        self.apply(LifecycleEvent::Dispose)
    }

    fn apply(&mut self, event: LifecycleEvent) -> Result<Transition, LifecycleError> {
        let from = self.state;
        let Some(to) = event.target_from(from) else {
            return Err(LifecycleError { from, event });
        };

        self.sequence += 1;
        let transition = Transition {
            sequence: self.sequence,
            from,
            event,
            to,
        };
        self.state = to;
        self.last_transition = Some(transition);
        self.history.push(transition);
        if self.history.len() > HISTORY_CAPACITY {
            let excess = self.history.len() - HISTORY_CAPACITY;
            self.history.drain(..excess);
        }

        // App callbacks for the event that just happened.
        match event {
            LifecycleEvent::Start => run(&mut self.init_hooks),
            LifecycleEvent::Pause => run(&mut self.pause_hooks),
            LifecycleEvent::Resume => run(&mut self.resume_hooks),
            LifecycleEvent::Dispose => run(&mut self.dispose_hooks),
        }

        // Host notification for the state that is now current.
        match to {
            LifecycleState::Started | LifecycleState::Resumed => self.host.foreground(),
            LifecycleState::Paused => self.host.background(),
            LifecycleState::Disposed => self.host.exit(),
            LifecycleState::Created => {}
        }

        if to.is_terminal() {
            // No callback may fire after dispose: drop them, not just the
            // vectors' contents.
            self.init_hooks = Vec::new();
            self.pause_hooks = Vec::new();
            self.resume_hooks = Vec::new();
            self.dispose_hooks = Vec::new();
        }

        Ok(transition)
    }
}

fn run(hooks: &mut Vec<Hook>) {
    for hook in hooks.iter_mut() {
        hook();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct RecordingHost {
        events: Arc<Mutex<Vec<&'static str>>>,
    }

    impl RecordingHost {
        fn take(&self) -> Vec<&'static str> {
            self.events.lock().unwrap().clone()
        }
    }

    impl HostRuntime for RecordingHost {
        fn foreground(&mut self) {
            self.events.lock().unwrap().push("foreground");
        }
        fn background(&mut self) {
            self.events.lock().unwrap().push("background");
        }
        fn exit(&mut self) {
            self.events.lock().unwrap().push("exit");
        }
    }

    #[derive(Clone, Default)]
    struct Counters {
        init: Arc<AtomicUsize>,
        pause: Arc<AtomicUsize>,
        resume: Arc<AtomicUsize>,
        dispose: Arc<AtomicUsize>,
    }

    impl Counters {
        fn lifecycle(&self) -> AppLifecycle {
            self.lifecycle_with_host(NoopHostRuntime)
        }

        fn lifecycle_with_host<H: HostRuntime + 'static>(&self, host: H) -> AppLifecycle {
            let mut lc = AppLifecycle::with_host(host);
            let init = Arc::clone(&self.init);
            lc.on_init(move || {
                init.fetch_add(1, Ordering::SeqCst);
            });
            let pause = Arc::clone(&self.pause);
            lc.on_pause(move || {
                pause.fetch_add(1, Ordering::SeqCst);
            });
            let resume = Arc::clone(&self.resume);
            lc.on_resume(move || {
                resume.fetch_add(1, Ordering::SeqCst);
            });
            let dispose = Arc::clone(&self.dispose);
            lc.on_dispose(move || {
                dispose.fetch_add(1, Ordering::SeqCst);
            });
            lc
        }

        fn counts(&self) -> (usize, usize, usize, usize) {
            (
                self.init.load(Ordering::SeqCst),
                self.pause.load(Ordering::SeqCst),
                self.resume.load(Ordering::SeqCst),
                self.dispose.load(Ordering::SeqCst),
            )
        }
    }

    #[test]
    fn legal_transition_table_is_exact() {
        use LifecycleEvent as E;
        use LifecycleState as S;
        let all_states = [S::Created, S::Started, S::Paused, S::Resumed, S::Disposed];
        let all_events = [E::Start, E::Pause, E::Resume, E::Dispose];

        let legal = [
            (S::Created, E::Start, S::Started),
            (S::Started, E::Pause, S::Paused),
            (S::Paused, E::Resume, S::Resumed),
            (S::Resumed, E::Pause, S::Paused),
            (S::Created, E::Dispose, S::Disposed),
            (S::Started, E::Dispose, S::Disposed),
            (S::Paused, E::Dispose, S::Disposed),
            (S::Resumed, E::Dispose, S::Disposed),
        ];

        for from in all_states {
            for event in all_events {
                let expected = legal
                    .iter()
                    .find(|(f, e, _)| *f == from && *e == event)
                    .map(|(_, _, to)| *to);
                assert_eq!(
                    event.target_from(from),
                    expected,
                    "transition table entry for {event} from {from}"
                );
            }
        }
    }

    #[test]
    fn legal_path_records_every_transition_and_runs_each_callback_once() {
        let counters = Counters::default();
        let host = RecordingHost::default();
        let mut lc = AppLifecycle::with_host(host.clone());
        let init = Arc::clone(&counters.init);
        lc.on_init(move || {
            init.fetch_add(1, Ordering::SeqCst);
        });
        let pause = Arc::clone(&counters.pause);
        lc.on_pause(move || {
            pause.fetch_add(1, Ordering::SeqCst);
        });
        let resume = Arc::clone(&counters.resume);
        lc.on_resume(move || {
            resume.fetch_add(1, Ordering::SeqCst);
        });
        let dispose = Arc::clone(&counters.dispose);
        lc.on_dispose(move || {
            dispose.fetch_add(1, Ordering::SeqCst);
        });

        assert_eq!(lc.state(), LifecycleState::Created);
        assert_eq!(lc.state_sequence(), 0);
        assert!(lc.history().is_empty());

        let t = lc.start().unwrap();
        assert_eq!(
            (t.sequence, t.from, t.event, t.to),
            (
                1,
                LifecycleState::Created,
                LifecycleEvent::Start,
                LifecycleState::Started
            )
        );
        assert!(lc.state().is_foreground());

        lc.pause().unwrap();
        lc.resume().unwrap();
        lc.pause().unwrap();
        lc.resume().unwrap();
        lc.dispose().unwrap();

        assert_eq!(
            counters.counts(),
            (1, 2, 2, 1),
            "init/dispose once, pause/resume per transition"
        );
        assert_eq!(lc.state(), LifecycleState::Disposed);
        assert!(lc.state().is_terminal());
        assert_eq!(lc.state_sequence(), 6);
        assert_eq!(
            lc.history().iter().map(|t| t.to).collect::<Vec<_>>(),
            vec![
                LifecycleState::Started,
                LifecycleState::Paused,
                LifecycleState::Resumed,
                LifecycleState::Paused,
                LifecycleState::Resumed,
                LifecycleState::Disposed,
            ]
        );
        assert_eq!(
            host.take(),
            vec![
                "foreground",
                "background",
                "foreground",
                "background",
                "foreground",
                "exit",
            ]
        );
    }

    #[test]
    fn illegal_transitions_are_reported_and_run_nothing() {
        use LifecycleEvent as E;
        use LifecycleState as S;

        // (state after setup, offending event)
        let cases: Vec<(S, E)> = vec![
            (S::Created, E::Pause),
            (S::Created, E::Resume),
            (S::Started, E::Start),
            (S::Started, E::Resume),
            (S::Paused, E::Start),
            (S::Paused, E::Pause),
            (S::Resumed, E::Start),
            (S::Resumed, E::Resume),
            (S::Disposed, E::Start),
            (S::Disposed, E::Pause),
            (S::Disposed, E::Resume),
            (S::Disposed, E::Dispose),
        ];

        for (state, event) in cases {
            let counters = Counters::default();
            let host = RecordingHost::default();
            let mut lc = counters.lifecycle_with_host(host.clone());
            drive_to(&mut lc, state);

            let before = lc.snapshot();
            let host_before = host.take();
            let counts_before = counters.counts();

            let err = match event {
                E::Start => lc.start().unwrap_err(),
                E::Pause => lc.pause().unwrap_err(),
                E::Resume => lc.resume().unwrap_err(),
                E::Dispose => lc.dispose().unwrap_err(),
            };

            assert_eq!(err.from, state, "error keeps the offending state");
            assert_eq!(err.event, event);
            assert!(err.to_string().contains(event.as_str()));
            assert_eq!(lc.snapshot(), before, "state/history unchanged on error");
            assert_eq!(counters.counts(), counts_before, "no callback may run");
            assert_eq!(host.take(), host_before, "no host notification may run");
        }
    }

    #[test]
    fn dispose_runs_once_and_clears_callbacks() {
        let counters = Counters::default();
        let mut lc = counters.lifecycle();
        lc.start().unwrap();
        lc.dispose().unwrap();

        let err = lc.dispose().unwrap_err();
        assert_eq!(
            (err.from, err.event),
            (LifecycleState::Disposed, LifecycleEvent::Dispose)
        );
        assert_eq!(lc.state(), LifecycleState::Disposed);
        assert_eq!(counters.counts(), (1, 0, 0, 1));

        // Registering after dispose does not resurrect the app, and no
        // transition may fire the new hook.
        let after = Arc::new(AtomicUsize::new(0));
        let after_clone = Arc::clone(&after);
        lc.on_dispose(move || {
            after_clone.fetch_add(1, Ordering::SeqCst);
        });
        assert!(lc.start().is_err());
        assert!(lc.pause().is_err());
        assert!(lc.resume().is_err());
        assert!(lc.dispose().is_err());
        assert_eq!(after.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn disposing_before_start_runs_only_the_dispose_hooks() {
        let counters = Counters::default();
        let mut lc = counters.lifecycle();
        lc.dispose().unwrap();
        assert_eq!(counters.counts(), (0, 0, 0, 1));
        assert_eq!(lc.state(), LifecycleState::Disposed);
    }

    #[test]
    fn history_is_bounded_but_sequence_keeps_counting() {
        let mut lc = AppLifecycle::new();
        lc.start().unwrap();
        for _ in 0..(HISTORY_CAPACITY * 2) {
            lc.pause().unwrap();
            lc.resume().unwrap();
        }
        assert_eq!(lc.history().len(), HISTORY_CAPACITY);
        assert_eq!(lc.history().last().unwrap().sequence, lc.state_sequence());
        assert_eq!(lc.state_sequence(), 1 + (HISTORY_CAPACITY as u64 * 2 * 2));

        // The log is chronological and the last entry matches `snapshot`.
        let snapshot = lc.snapshot();
        assert_eq!(
            snapshot.last_transition,
            Some(*lc.history().last().unwrap())
        );
        assert_eq!(snapshot.sequence, lc.state_sequence());
        assert!(lc
            .history()
            .windows(2)
            .all(|w| w[0].sequence + 1 == w[1].sequence));
    }

    #[test]
    fn noop_host_accepts_the_full_path() {
        let mut lc = AppLifecycle::new();
        lc.start().unwrap();
        lc.pause().unwrap();
        lc.resume().unwrap();
        lc.dispose().unwrap();
        assert_eq!(lc.state(), LifecycleState::Disposed);
        assert_eq!(lc.history().len(), 4);
    }

    fn drive_to(lc: &mut AppLifecycle, target: LifecycleState) {
        match target {
            LifecycleState::Created => {}
            LifecycleState::Started => {
                lc.start().unwrap();
            }
            LifecycleState::Paused => {
                lc.start().unwrap();
                lc.pause().unwrap();
            }
            LifecycleState::Resumed => {
                lc.start().unwrap();
                lc.pause().unwrap();
                lc.resume().unwrap();
            }
            LifecycleState::Disposed => {
                lc.start().unwrap();
                lc.dispose().unwrap();
            }
        }
        assert_eq!(lc.state(), target);
    }
}
