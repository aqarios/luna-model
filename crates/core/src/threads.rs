//! Thread pools for parallel work in this crate, with the `parallel` Cargo
//! feature only. Without it, all work runs serially and nothing reads
//! `LM_THREADS`.
//!
//! The environment variable `LM_THREADS` sets the most threads that a call
//! uses: unset or `0` allows all available threads, and `n` allows `n`
//! threads. A parallel caller reads [`max_threads`] and runs serially if it
//! is 1 or if its input is too small to gain from threads. Otherwise it runs
//! its work in `pool(threads)?.install(..)` with up to `max_threads()?`
//! threads.

use lunamodel_error::{LunaModelError, LunaModelResult};
use rayon::{ThreadPool, ThreadPoolBuilder};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

/// Environment variable that sets the most threads that a call uses.
pub const THREADS_ENV: &str = "LM_THREADS";

/// Most threads that a call uses, as `LM_THREADS` sets it.
pub fn max_threads() -> LunaModelResult<usize> {
    match std::env::var(THREADS_ENV) {
        Ok(v) => parse_threads(&v),
        Err(_) => Ok(available()),
    }
}

/// Number of threads for the value `v` of `LM_THREADS`.
fn parse_threads(v: &str) -> LunaModelResult<usize> {
    match v.trim().parse::<usize>() {
        Ok(0) => Ok(available()),
        Ok(n) => Ok(n),
        Err(_) => Err(LunaModelError::Computation(
            format!("{THREADS_ENV} must be a non-negative integer, got '{v}'.").into(),
        )),
    }
}

fn available() -> usize {
    // On Linux, `available_parallelism` reads cgroup files, about 17 µs per call.
    static AVAILABLE: OnceLock<usize> = OnceLock::new();
    *AVAILABLE.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// Shared thread pool with `threads` threads. The first call for a thread
/// count builds the pool, and later calls get the same pool.
pub fn pool(threads: usize) -> LunaModelResult<Arc<ThreadPool>> {
    /// Pools by thread count, and the id of the process that built them.
    static POOLS: Mutex<(u32, BTreeMap<usize, Arc<ThreadPool>>)> = Mutex::new((0, BTreeMap::new()));
    // A panic cannot leave the map half-changed, so a poisoned lock is still usable.
    let mut guard = POOLS.lock().unwrap_or_else(PoisonError::into_inner);
    let (pid, pools) = &mut *guard;
    if *pid != std::process::id() {
        // In a forked child the workers of inherited pools do not exist. Dropping
        // the pools could touch state that was copied mid-operation, so leak them.
        std::mem::forget(std::mem::take(pools));
        *pid = std::process::id();
    }
    if let Some(pool) = pools.get(&threads) {
        return Ok(pool.clone());
    }
    let pool = ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .map_err(|e| LunaModelError::Computation(e.to_string().into()))?;
    let pool = Arc::new(pool);
    pools.insert(threads, pool.clone());
    Ok(pool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_thread_counts() {
        assert_eq!(parse_threads("3").unwrap(), 3);
        assert_eq!(parse_threads(" 12 ").unwrap(), 12);
        assert_eq!(parse_threads("0").unwrap(), available());
        for bad in ["", "-1", "1.5", "many"] {
            let msg = parse_threads(bad).unwrap_err().to_string();
            assert!(
                msg.contains(THREADS_ENV) && msg.contains(&format!("'{bad}'")),
                "{msg}"
            );
        }
    }

    #[test]
    fn calls_with_the_same_thread_count_share_a_pool() {
        let (a, b, c) = (pool(3).unwrap(), pool(3).unwrap(), pool(2).unwrap());
        assert!(Arc::ptr_eq(&a, &b));
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!((a.current_num_threads(), c.current_num_threads()), (3, 2));
    }
}
