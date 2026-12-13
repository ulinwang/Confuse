//! Isolated runtime with no native bindings. The caller owns process isolation.
use anyhow::Result;
use std::time::{Duration, Instant};

pub(crate) fn with_evaluation_runtime<T>(
    run: impl for<'js> FnOnce(rquickjs::Ctx<'js>) -> Result<T>,
) -> Result<T> {
    let runtime = rquickjs::Runtime::new()?;
    runtime.set_memory_limit(24 * 1024 * 1024);
    runtime.set_max_stack_size(256 * 1024);
    let deadline = Instant::now() + Duration::from_millis(750);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = rquickjs::Context::full(&runtime)?;
    context.with(run)
}
