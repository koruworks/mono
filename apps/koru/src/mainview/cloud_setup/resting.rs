// SPDX-License-Identifier: MPL-2.0
//! Bots whose Pod sleeps or is on its way up.
//!
//! Nothing in Koru wakes a Pod yet. A helper that is told `sleeping` or
//! `waking` stops and says so in its exit code. Starting it again would
//! spend one of the few session opens an account has in ten minutes and be
//! told the same. So such a Bot is left alone until the Pod listing, which
//! is a read, shows its Pod as anything else. Then the helper is started
//! again on the schedule it always had.
use koru_agent_wire::BotPod;
use std::collections::BTreeSet;
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Resting(BTreeSet<Uuid>);

impl Resting {
    /// A helper that ended. 8 and 9 are its exit codes for a Pod that sleeps
    /// and a Pod that is waking.
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn ended(&mut self, bot: Uuid, code: Option<i32>) {
        if matches!(code, Some(8 | 9)) {
            self.0.insert(bot);
        }
    }

    /// Whether to leave `bot` alone on this pass.
    pub(super) fn holds(&mut self, bot: Uuid, pods: &[BotPod]) -> bool {
        let hosts = |pod: &&BotPod| {
            pod.bots
                .iter()
                .any(|hosted| Uuid::parse_str(hosted).ok() == Some(bot))
        };
        match pods.iter().find(hosts) {
            // The listing says so itself: no session open is spent to hear it.
            Some(pod) if super::capabilities::resting(pod) => {
                self.0.insert(bot);
                true
            }
            // Listed as anything else: the helper may be started again.
            Some(_) => {
                self.0.remove(&bot);
                false
            }
            // Not listed, because the listing has not arrived or could not
            // be read: what the helper last said stands.
            None => self.0.contains(&bot),
        }
    }

    /// Forget every Bot `keep` does not name.
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn retain(&mut self, keep: impl Fn(Uuid) -> bool) {
        self.0.retain(|bot| keep(*bot));
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn bots(&self) -> impl Iterator<Item = Uuid> + '_ {
        self.0.iter().copied()
    }
}
