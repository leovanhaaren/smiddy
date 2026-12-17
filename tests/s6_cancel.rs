#[path = "common/claude.rs"]
mod claude;
mod common;
use claude::*;
use std::time::{Duration, Instant};
#[test]
fn workspace_x_stops_backend() {
    let h = home();
    let (_, pid) = h.hanging();
    let start = Instant::now();
    h.ui("\x1b\nx\n", true, true);
    h.wait("turn_cancelled");
    gone(pid, start);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(h.file("calls").lines().count(), 2);
}
