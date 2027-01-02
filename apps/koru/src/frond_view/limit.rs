// SPDX-License-Identifier: MPL-2.0

//! How many apps run at once in one Koru process.
//!
//! A script is a thread and a heap of its own, and a person can open more
//! tabs than anybody looks at. So the ones in Koru's tabs share
//! [`MOST`] seats. When all are taken and one more starts, the app that is
//! hidden and was looked at longest ago is asked to give its seat up: it
//! stops, and starts again from its beginning when it is shown. One that is on
//! screen is never asked, so a window split five ways runs five.
//!
//! A window of its own is a process of its own and takes no seat here.
//!
//! **Kept per thread, which is per process for Koru:** every window of a
//! process is drawn by the one thread that made it. It is also what keeps two
//! tests from counting each other's apps.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

/// The most apps that run at once in one Koru process.
pub(crate) const MOST: usize = 4;

struct Taken {
    seen: Instant,
    shown: bool,
    /// Asked to give the seat up.
    asked: bool,
    wake: super::Wake,
}

thread_local! {
    static SEATS: RefCell<Vec<Rc<RefCell<Taken>>>> = const { RefCell::new(Vec::new()) };
}

/// A seat among the running, held for as long as a pane's script runs.
pub(super) struct Seat(Rc<RefCell<Taken>>);

impl Seat {
    /// Take a seat for an app that is on screen, and ask for another's if
    /// that is one too many. `wake` is how this one is told, if it is ever the
    /// one asked.
    pub fn take(now: Instant, wake: super::Wake) -> Self {
        let seat = Rc::new(RefCell::new(Taken {
            seen: now,
            shown: true,
            asked: false,
            wake,
        }));
        SEATS.with_borrow_mut(|seats| {
            seats.push(seat.clone());
            loop {
                let staying = seats.iter().filter(|seat| !seat.borrow().asked).count();
                if staying <= MOST {
                    break;
                }
                let longest = seats
                    .iter()
                    .filter(|seat| {
                        let seat = seat.borrow();
                        !seat.shown && !seat.asked
                    })
                    .min_by_key(|seat| seat.borrow().seen);
                // Every one of them is on screen.
                let Some(longest) = longest else {
                    break;
                };
                let mut longest = longest.borrow_mut();
                longest.asked = true;
                // Its window may have nothing else to wake for.
                (longest.wake)();
            }
        });
        Self(seat)
    }

    /// The pane went on screen or off it.
    pub fn note(&self, shown: bool, now: Instant) {
        let mut seat = self.0.borrow_mut();
        seat.shown = shown;
        if shown {
            seat.seen = now;
        }
    }

    /// Whether this app is the one that has to stop.
    pub fn asked(&self) -> bool {
        self.0.borrow().asked
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        SEATS.with_borrow_mut(|seats| seats.retain(|seat| !Rc::ptr_eq(seat, &self.0)));
    }
}

#[cfg(test)]
pub(super) fn taken() -> usize {
    SEATS.with_borrow(|seats| seats.iter().filter(|seat| !seat.borrow().asked).count())
}
