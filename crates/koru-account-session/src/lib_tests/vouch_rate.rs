// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn device_vouch_issuance_has_its_own_bounded_budget() {
    assert_eq!(
        DEVICE_VOUCH_RATE,
        RatePolicy {
            scope: RateLimitScope::DeviceOperation,
            limit: 60,
            window_millis: 600_000,
        }
    );
    let h = Harness::new();
    let service = h.service();
    let vouch = || RateLimitSubject::DeviceVouch {
        identity: identity(),
        device: device_id(),
    };
    for _ in 0..DEVICE_VOUCH_RATE.limit {
        assert!(pollster::block_on(service.check_rate(vouch())).is_ok());
    }
    let denied = pollster::block_on(service.rate_decision(vouch())).unwrap();
    assert!(!denied.allowed);
    assert_eq!(
        denied.retry_after_millis,
        Some(DEVICE_VOUCH_RATE.window_millis)
    );
    // A spent vouch budget leaves every other device budget, and another
    // device of the same account, untouched.
    let other_device = DeviceId::parse("40000000-0000-4000-8000-000000000005").unwrap();
    for subject in [
        RateLimitSubject::DeviceOperation {
            identity: identity(),
            device: device_id(),
        },
        RateLimitSubject::Enrollment {
            identity: identity(),
            device: device_id(),
            operation: EnrollmentRateOperation::Attestation,
        },
        RateLimitSubject::DeviceVouch {
            identity: identity(),
            device: other_device,
        },
    ] {
        assert!(pollster::block_on(service.check_rate(subject)).is_ok());
    }
    h.clock
        .0
        .fetch_add(DEVICE_VOUCH_RATE.window_millis as i64, Ordering::SeqCst);
    assert!(pollster::block_on(service.check_rate(vouch())).is_ok());
}
