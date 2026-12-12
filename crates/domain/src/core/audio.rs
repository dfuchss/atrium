//! The audio of the views: muted while Do Not Disturb is on, except for an account whose view
//! or one of its in-app windows captures the microphone or camera, so a call stays audible.
//! A view that plays sound is shown in the sidebar, and rings (asks for attention) when its
//! account has *Ring when playing sound* on.

use uuid::Uuid;

use super::notifications::notification_prefix;
use super::{Core, Effect, NotificationReq};
use crate::model::Account;

/// How long an account rings before its notification goes out, so that a short sound (a
/// message chime, which the page notifies itself) does not add one.
pub(super) const RING_NOTIFY_MS: u64 = 2000;
/// Body of the notification of a ringing account.
pub(super) const RINGING_BODY: &str = "Ringing";

impl Core {
    /// Whether the audio of `account`'s view and windows is muted now.
    pub(super) fn audio_muted(&self, account: Uuid) -> bool {
        self.settings().dnd && !self.capturing.contains_key(&account)
    }

    /// `SetAudioMuted` for the loaded views if Do Not Disturb changed from `was`; capturing
    /// accounts keep their audio either way.
    pub(super) fn dnd_changed(&self, was: bool) -> Vec<Effect> {
        let muted = self.settings().dnd;
        if muted == was {
            return vec![];
        }
        self.loaded_account_ids()
            .into_iter()
            .filter(|account| !self.capturing.contains_key(account))
            .map(|account| Effect::SetAudioMuted { account, muted })
            .collect()
    }

    /// Records whether `window` (None: the view) of `account` captures; under Do Not Disturb
    /// the account's audio follows. Ignored for an account without a view (a late report).
    pub(super) fn capture_changed(
        &mut self,
        account: Uuid,
        window: Option<String>,
        active: bool,
    ) -> Vec<Effect> {
        if !self.is_loaded(account) {
            return vec![];
        }
        let was_capturing = self.capturing.contains_key(&account);
        let sources = self.capturing.entry(account).or_default();
        let source = window.as_deref().unwrap_or("view").to_string();
        let changed = if active {
            sources.insert(window)
        } else {
            sources.remove(&window)
        };
        if sources.is_empty() {
            self.capturing.remove(&account);
        }
        if !changed {
            return vec![];
        }
        let state = if active { "started" } else { "stopped" };
        let mut effects = vec![Effect::Log(format!(
            "[{account}] capture {state} ({source})"
        ))];
        if self.settings().dnd && was_capturing != self.capturing.contains_key(&account) {
            effects.push(Effect::SetAudioMuted {
                account,
                muted: self.audio_muted(account),
            });
        }
        effects
    }

    /// Records whether `account`'s view plays sound; ignored for an account without a view (a
    /// late report). The sidebar shows it; [`Core::attention_if_changed`] follows.
    pub(super) fn playing_audio_changed(&mut self, account: Uuid, playing: bool) -> Vec<Effect> {
        if !self.is_loaded(account) {
            return vec![];
        }
        let changed = if playing {
            self.playing_audio.insert(account)
        } else {
            self.playing_audio.remove(&account)
        };
        if !changed {
            return vec![];
        }
        let state = if playing { "started" } else { "stopped" };
        vec![
            Effect::Log(format!("[{account}] sound {state}")),
            self.emit(),
        ]
    }

    /// Whether `account` rings: its loaded view plays sound and it has *Ring when playing sound*
    /// on, while it is not in a call itself (capturing) and Do Not Disturb is off.
    pub(super) fn ringing(&self, account: &Account) -> bool {
        account.settings.sound_alert
            && self.playing_audio.contains(&account.id)
            && self.is_loaded(account.id)
            && !self.capturing.contains_key(&account.id)
            && !self.settings().dnd
    }

    /// One notification per ring, once the account has rung for [`RING_NOTIFY_MS`] (tick
    /// clock); none for an account with notifications off.
    pub(super) fn ringing_notifications(&mut self) -> Vec<Effect> {
        let now_ms = self.last_tick_ms.unwrap_or(0);
        let ringing: Vec<Uuid> = self
            .persisted
            .accounts
            .iter()
            .filter(|account| self.ringing(account))
            .map(|account| account.id)
            .collect();
        self.ringing_since
            .retain(|account, _| ringing.contains(account));
        let mut due = vec![];
        for account in ringing {
            let since = self.ringing_since.entry(account).or_insert(Some(now_ms));
            if since.is_some_and(|since| now_ms.saturating_sub(since) >= RING_NOTIFY_MS) {
                *since = None;
                due.push(account);
            }
        }
        let mut effects = vec![];
        for account_id in due {
            let Some(account) = self.account(account_id) else {
                continue;
            };
            if account.settings.muted {
                continue;
            }
            let service_name = self
                .registry
                .get(&account.service)
                .map_or(account.service.as_str(), |service| service.name.as_str());
            effects.push(Effect::Log(format!("[{account_id}] ringing notification")));
            effects.push(Effect::Notify(NotificationReq {
                account: account_id,
                shim_id: None,
                title: notification_prefix(service_name, &account.settings.label),
                body: RINGING_BODY.to_string(),
                sound: false,
            }));
        }
        effects
    }

    /// `SetAttention` when whether any account rings changed, or the shake setting while one
    /// does.
    pub(super) fn attention_if_changed(&mut self) -> Option<Effect> {
        let active = self
            .persisted
            .accounts
            .iter()
            .any(|account| self.ringing(account));
        let attention = (active, active && self.settings().shake_on_alert);
        if attention == self.last_attention {
            return None;
        }
        self.last_attention = attention;
        Some(Effect::SetAttention {
            active: attention.0,
            shake: attention.1,
        })
    }
}
