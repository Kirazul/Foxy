//! The user's hand: when they last touched the mouse or keyboard, and whether Foxy is borrowing the real input.
//!
//! `foxy-guard`'s low-level hooks call [`user_input`] for every event that is not Foxy's own (untagged). The few
//! actions that need the real mouse or keyboard (`foxy-hands`' borrow) wait until the user has been still for a
//! moment, and stop at once when [`interrupt_flag`] is set: by the user's next event, or by Stop.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

static EPOCH: OnceLock<Instant> = OnceLock::new();
/// Milliseconds after [`EPOCH`] of the user's last event, plus one (0 = none seen yet).
static LAST_INPUT: AtomicU64 = AtomicU64::new(0);
/// The same mark for the user's last event inside the window Foxy works in.
static LAST_IN_WORK: AtomicU64 = AtomicU64::new(0);
static BORROWING: AtomicBool = AtomicBool::new(false);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

fn now_ms() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// The user moved the mouse, clicked, scrolled or pressed a key. Interrupts a borrow in progress.
pub fn user_input() {
    LAST_INPUT.store(now_ms() + 1, Ordering::SeqCst);
    if BORROWING.load(Ordering::SeqCst) {
        INTERRUPTED.store(true, Ordering::SeqCst);
    }
}

/// How long the user's hands have been still ([`Duration::MAX`] if they haven't touched anything yet).
pub fn idle() -> Duration {
    idle_between(LAST_INPUT.load(Ordering::SeqCst), now_ms())
}

/// Stillness from the stored last-input mark and the current time, both in ms after the epoch.
pub fn idle_between(last_mark: u64, now: u64) -> Duration {
    if last_mark == 0 {
        return Duration::MAX;
    }
    let last = last_mark - 1;
    Duration::from_millis(now.saturating_sub(last))
}

/// The user clicked, scrolled or typed inside the window Foxy works in: Foxy yields until they are done.
pub fn user_in_work() {
    LAST_IN_WORK.store(now_ms() + 1, Ordering::SeqCst);
}

/// How long since the user last worked inside Foxy's window.
pub fn work_idle() -> Duration {
    idle_between(LAST_IN_WORK.load(Ordering::SeqCst), now_ms())
}

/// Foxy takes the real mouse and keyboard for one quick action. Clears an old interruption.
pub fn begin_borrow() {
    INTERRUPTED.store(false, Ordering::SeqCst);
    BORROWING.store(true, Ordering::SeqCst);
}

/// The borrow is over. Returns true when it was interrupted.
pub fn end_borrow() -> bool {
    BORROWING.store(false, Ordering::SeqCst);
    INTERRUPTED.swap(false, Ordering::SeqCst)
}

/// True while Foxy borrows the real input.
pub fn borrowing() -> bool {
    BORROWING.load(Ordering::SeqCst)
}

/// Stops the borrow in progress (Stop was pressed, or the user took over).
pub fn interrupt() {
    if BORROWING.load(Ordering::SeqCst) {
        INTERRUPTED.store(true, Ordering::SeqCst);
    }
}

/// The flag a borrowed action checks before each event, like a cancel flag.
pub fn interrupt_flag() -> &'static AtomicBool {
    &INTERRUPTED
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_counts_from_the_last_event() {
        assert_eq!(idle_between(0, 5000), Duration::MAX, "no event yet: idle");
        assert_eq!(idle_between(1001, 1400), Duration::from_millis(400));
        assert_eq!(idle_between(2001, 1500), Duration::ZERO, "a clock read before the event");
    }

    #[test]
    fn input_interrupts_only_a_borrow() {
        // The only test touching the global state.
        user_input();
        assert!(idle() < Duration::from_secs(1));
        assert!(!interrupt_flag().load(Ordering::SeqCst), "no borrow, nothing to interrupt");
        begin_borrow();
        assert!(borrowing() && !interrupt_flag().load(Ordering::SeqCst));
        user_input();
        assert!(interrupt_flag().load(Ordering::SeqCst));
        assert!(end_borrow(), "the borrow reports the interruption");
        assert!(!borrowing() && !interrupt_flag().load(Ordering::SeqCst));
        begin_borrow();
        interrupt();
        assert!(end_borrow());
        assert!(!end_borrow(), "reported once");
        user_in_work();
        assert!(work_idle() < Duration::from_secs(1));
    }
}
