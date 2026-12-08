// alap/src/runtime.rs — Application Runtime Engine for Alap
use crate::component::Component;
use crate::lifecycle::{AppLifecycle, HostRuntime};
use crate::router::Router;
use crate::state::{RestoreReport, StateError, StateStore};
use std::collections::HashMap;
use std::path::Path;

pub type EventHandler = Box<dyn FnMut() + Send + 'static>;

/// Represents an active Alap application execution instance.
pub struct AlapApp {
    pub name: String,
    pub state_store: StateStore,
    pub lifecycle: AppLifecycle,
    pub router: Router,
    handlers: HashMap<String, EventHandler>,
}

impl AlapApp {
    pub fn new<S: Into<String>>(name: S) -> Self {
        Self::with_host(name, crate::lifecycle::NoopHostRuntime)
    }

    /// Build an app whose lifecycle transitions are reported to `host`.
    ///
    /// The host owns the OS side effect (foreground/background/exit); `alap`
    /// itself never calls `nilrt` or the shell.
    pub fn with_host<S: Into<String>, H: HostRuntime + 'static>(name: S, host: H) -> Self {
        Self {
            name: name.into(),
            state_store: StateStore::new(),
            lifecycle: AppLifecycle::with_host(host),
            router: Router::new(),
            handlers: HashMap::new(),
        }
    }

    /// Register a named event handler for UI buttons/switches.
    pub fn register_handler<S: Into<String>, F: FnMut() + Send + 'static>(
        &mut self,
        id: S,
        handler: F,
    ) {
        self.handlers.insert(id.into(), Box::new(handler));
    }

    /// Dispatch a UI event by ID (e.g., button press). Returns true if a handler executed.
    pub fn dispatch_event(&mut self, id: &str) -> bool {
        if let Some(handler) = self.handlers.get_mut(id) {
            handler();
            true
        } else {
            false
        }
    }

    /// Render the current screen from the router.
    pub fn render(&self) -> Option<Component> {
        self.router.render_current()
    }

    /// Persist all reactive state through [`StateStore::save`].
    pub fn save_state(&self, path: &Path) -> Result<(), StateError> {
        self.state_store.save(path)
    }

    /// Restore reactive state through [`StateStore::restore`].
    pub fn restore_state(&self, path: &Path) -> Result<RestoreReport, StateError> {
        self.state_store.restore(path)
    }
}
