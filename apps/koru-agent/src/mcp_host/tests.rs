// SPDX-License-Identifier: MPL-2.0

use std::time::{Duration, Instant};

use koru_agent_worker::machine::{Action, Backoff, Event, Machine, RestartBudget, State};

/// Supervisor lifecycle proof for the MCP worker:
/// hold-before-stop parks supervision so no respawn occurs during the Windows
/// update window, stop terminates cleanly, and resume restores service after an
/// aborted update.
#[test]
fn hold_before_stop_blocks_respawn_and_resume_restores_service() {
    let mut machine = Machine::starting(
        RestartBudget {
            max_restarts: 3,
            window: Duration::from_secs(60),
        },
        Backoff {
            initial: Duration::from_millis(100),
            max: Duration::from_secs(5),
        },
    );
    let mut now = Instant::now();

    assert_eq!(machine.on(Event::Ready, now), Action::None);
    assert_eq!(machine.state(), State::Ready);

    // Update window: Hold parks supervision without spawning.
    assert_eq!(machine.on(Event::Hold, now), Action::None);
    assert_eq!(machine.state(), State::Stopping);

    // Child exits while held -> NO respawn (remains Stopping, child_alive == false).
    now += Duration::from_secs(1);
    assert_eq!(machine.on(Event::Exited, now), Action::None);
    assert_eq!(machine.state(), State::Stopping);
    assert!(!machine.child_alive());

    // Aborted update: Resume spawns a fresh child generation.
    now += Duration::from_secs(1);
    assert_eq!(machine.on(Event::Resume, now), Action::Spawn);
    assert_eq!(machine.state(), State::Starting);
    assert!(machine.child_alive());
}
