impl SharedMemory {
    // `wait` for a module built with `--epoch`: the park is cut into slices of at most
    // 10 ms and `interrupted` (the epoch deadline check) runs between them, so a bump
    // reaches a thread blocked here. Returns 0 (woken), 1 (value mismatch) or 2 (timed
    // out); an interrupted waiter leaves the queue and traps. Keep the park protocol in
    // step with `wait` above.
    #[allow(dead_code)]
    fn wait_epoch(
        &self,
        addr: u64,
        expected: u64,
        width: usize,
        timeout_ns: i64,
        interrupted: &dyn Fn() -> bool,
    ) -> i32 {
        self.atomic_cell(addr, width);
        let mut park = self.0.park.lock().unwrap();
        if self.atomic_load(addr, width) != (expected & shared_width_mask(width)) {
            return 1;
        }
        let ticket = park.next_ticket;
        park.next_ticket = ticket.wrapping_add(1);
        park.queues.entry(addr).or_default().push_back(ticket);
        let deadline = if timeout_ns < 0 {
            None
        } else {
            Some(std::time::Instant::now() + std::time::Duration::from_nanos(timeout_ns as u64))
        };
        let slice = std::time::Duration::from_millis(10);
        loop {
            if park.woken.remove(&ticket) {
                return 0;
            }
            let stop = interrupted();
            if stop || deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                // Not chosen by any `notify`: leave the queue.
                if let Some(q) = park.queues.get_mut(&addr) {
                    q.retain(|t| *t != ticket);
                }
                if stop {
                    // Unwinding with the lock held would poison it for the other threads.
                    drop(park);
                    trap_epoch_deadline();
                }
                return 2;
            }
            let left = deadline.map_or(slice, |d| {
                d.saturating_duration_since(std::time::Instant::now())
            });
            park = self.0.cvar.wait_timeout(park, left.min(slice)).unwrap().0;
        }
    }
}
