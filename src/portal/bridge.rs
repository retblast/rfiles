//! Bridge between GPUI picker windows and background D-Bus handling.
//!
//! `ExitSlot` is single-threaded. Background work must send
//! `AppOutcome` over a channel and let the GPUI thread consume it
//! before calling [`PickerBridge::resolve`].

use super::spec::PickerSelection;
use async_channel::{Receiver, Sender, bounded};
use meniscus_ui::app::{AppOutcome, ExitSlot};

/// Owns the picker's exit slot and forwards outcomes over a channel.
#[derive(Clone)]
pub struct PickerBridge {
    slot: ExitSlot<PickerSelection>,
    sender: Sender<AppOutcome<PickerSelection>>,
}

impl PickerBridge {
    /// Create a bridge with a fresh slot and a bounded outcome channel.
    /// Returns the bridge and the receiving end.
    pub fn new() -> (Self, Receiver<AppOutcome<PickerSelection>>) {
        let (sender, receiver) = bounded(1);
        (
            Self {
                slot: ExitSlot::new(),
                sender,
            },
            receiver,
        )
    }

    /// Wrap an existing slot with a fresh outcome channel.
    pub fn with_slot(
        slot: ExitSlot<PickerSelection>,
    ) -> (Self, Receiver<AppOutcome<PickerSelection>>) {
        let (sender, receiver) = bounded(1);
        (Self { slot, sender }, receiver)
    }

    /// Clone of the underlying exit slot (GPUI thread use only).
    pub fn slot(&self) -> ExitSlot<PickerSelection> {
        self.slot.clone()
    }

    /// Whether the slot has been resolved.
    pub fn is_resolved(&self) -> bool {
        self.slot.is_resolved()
    }

    /// Resolve the slot. Returns `true` only for the first resolution.
    pub fn resolve(&self, outcome: AppOutcome<PickerSelection>) -> bool {
        self.slot.resolve(outcome)
    }

    /// Queue an outcome for the GPUI thread to consume and resolve from.
    /// Best-effort: a closed or full channel is ignored, the slot is
    /// still the source of truth.
    pub fn forward(&self, outcome: AppOutcome<PickerSelection>) {
        let _ = self.sender.try_send(outcome);
    }

    /// Consume the bridge and return the final outcome, or `Cancelled`
    /// if it was never resolved.
    pub fn into_outcome(self) -> AppOutcome<PickerSelection> {
        self.slot.into_outcome()
    }
}

/// Create a standalone outcome channel pair, e.g. when the receiver
/// lives in `cx.spawn` and the sender in a D-Bus handler.
pub fn create_outcome_channel() -> (
    Sender<AppOutcome<PickerSelection>>,
    Receiver<AppOutcome<PickerSelection>>,
) {
    bounded(1)
}

/// True only when the closed window is the picker's target window.
/// Guards against cancelling on unrelated window closes.
pub fn should_cancel_on_close<T: PartialEq>(target_id: &T, closed_id: &T) -> bool {
    target_id == closed_id
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn should_cancel_only_for_target() {
        assert!(should_cancel_on_close(&7u64, &7u64));
        assert!(!should_cancel_on_close(&7u64, &8u64));
    }

    #[test]
    fn resolve_first_wins_and_into_outcome_reports_it() {
        let (bridge, _rx) = PickerBridge::new();
        assert!(bridge.resolve(AppOutcome::Accepted(PickerSelection::single(
            PathBuf::from("/tmp/a.txt")
        ))));
        assert!(!bridge.resolve(AppOutcome::Cancelled));
        assert!(bridge.is_resolved());
        match bridge.into_outcome() {
            AppOutcome::Accepted(sel) => assert_eq!(sel.paths, vec![PathBuf::from("/tmp/a.txt")]),
            AppOutcome::Cancelled => panic!("expected accepted outcome"),
        }
    }

    #[test]
    fn unresolved_bridge_is_cancelled() {
        let (bridge, _rx) = PickerBridge::new();
        assert_eq!(bridge.into_outcome(), AppOutcome::Cancelled);
    }

    #[test]
    fn with_slot_forward_and_slot_accessor() {
        let slot: ExitSlot<PickerSelection> = ExitSlot::new();
        let (bridge, rx) = PickerBridge::with_slot(slot);
        assert!(!bridge.is_resolved());
        bridge.forward(AppOutcome::Accepted(PickerSelection::single(
            PathBuf::from("/tmp/b.txt"),
        )));
        match rx.try_recv() {
            Ok(AppOutcome::Accepted(sel)) => {
                assert_eq!(sel.paths, vec![PathBuf::from("/tmp/b.txt")])
            }
            _ => panic!("expected forwarded accepted outcome"),
        }
        bridge.slot().resolve(AppOutcome::Cancelled);
        assert!(bridge.is_resolved());
    }

    #[test]
    fn outcome_channel_carries_cancelled() {
        let (tx, rx) = create_outcome_channel();
        let _ = tx.try_send(AppOutcome::Cancelled);
        match rx.try_recv() {
            Ok(outcome) => assert_eq!(outcome, AppOutcome::Cancelled),
            Err(_) => panic!("expected queued outcome"),
        }
    }
}
