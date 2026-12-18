use std::{
    cell::Cell,
    fmt::Arguments,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static TOTAL_HTTP_ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static REPORTED_RESPONSES: AtomicU64 = AtomicU64::new(0);
static REPORTED_TOKENS: AtomicU64 = AtomicU64::new(0);

pub fn usage_snapshot() -> (u64, u64, u64) {
    (
        TOTAL_HTTP_ATTEMPTS.load(Ordering::Relaxed),
        REPORTED_RESPONSES.load(Ordering::Relaxed),
        REPORTED_TOKENS.load(Ordering::Relaxed),
    )
}

pub fn record_reported_tokens(total: Option<u64>) {
    if current().is_some() {
        if let Some(total) = total {
            REPORTED_RESPONSES.fetch_add(1, Ordering::Relaxed);
            REPORTED_TOKENS.fetch_add(total, Ordering::Relaxed);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Trace {
    id: u64,
    started_at: Instant,
}

thread_local! {
    static CURRENT: Cell<Option<Trace>> = const { Cell::new(None) };
    static HTTP_ATTEMPTS: Cell<u32> = const { Cell::new(0) };
}

impl Trace {
    pub fn new(started_at: Instant) -> Self {
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            started_at,
        }
    }

    pub fn log(self, stage: &str, details: Arguments<'_>) {
        eprintln!(
            "[Neo][Trace id={}] stage={stage} elapsed_ms={} {details}",
            self.id,
            self.started_at.elapsed().as_millis(),
        );
    }

    pub fn enter(self, phase: &'static str) -> Scope {
        let previous = CURRENT.replace(Some(self));
        let previous_attempts = HTTP_ATTEMPTS.replace(0);
        Scope {
            trace: self,
            previous,
            previous_attempts,
            phase,
            started_at: Instant::now(),
        }
    }
}

pub struct Scope {
    trace: Trace,
    previous: Option<Trace>,
    previous_attempts: u32,
    phase: &'static str,
    started_at: Instant,
}

impl Drop for Scope {
    fn drop(&mut self) {
        let attempts = HTTP_ATTEMPTS.replace(self.previous_attempts);
        CURRENT.set(self.previous);
        self.trace.log(
            self.phase,
            format_args!(
                "duration_ms={} http_attempts={attempts}",
                self.started_at.elapsed().as_millis()
            ),
        );
    }
}

pub fn current() -> Option<Trace> {
    CURRENT.get()
}

pub fn log(stage: &str, details: Arguments<'_>) {
    if let Some(trace) = current() {
        trace.log(stage, details);
    }
}

pub fn http_attempt() -> Option<u32> {
    current()?;
    TOTAL_HTTP_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
    Some(HTTP_ATTEMPTS.with(|count| {
        let attempt = count.get() + 1;
        count.set(attempt);
        attempt
    }))
}
