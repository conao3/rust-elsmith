use std::sync::atomic::{AtomicBool, Ordering};

leanfran::lean! {
    pub mod proved;
    r#"
    inductive Phase where
      | fresh | ready | running | stopped | exited
      deriving DecidableEq, Repr

    inductive Event where
      | initialize | initialized | request | shutdown | exit
      deriving DecidableEq, Repr

    def transition (phase : Phase) (event : Event) : Option Phase :=
      match phase, event with
      | _, .exit => some .exited
      | .fresh, .initialize => some .ready
      | .ready, .initialized => some .running
      | .running, .request => some .running
      | .running, .shutdown => some .stopped
      | _, _ => none

    theorem ready_iff_initialize (phase : Phase) (event : Event) :
        transition phase event = some .ready ↔ phase = .fresh ∧ event = .initialize := by
      cases phase <;> cases event <;> simp [transition]

    theorem running_iff_initialized_or_request (phase : Phase) (event : Event) :
        transition phase event = some .running ↔
          (phase = .ready ∧ event = .initialized) ∨ (phase = .running ∧ event = .request) := by
      cases phase <;> cases event <;> simp [transition]

    theorem stopped_iff_shutdown (phase : Phase) (event : Event) :
        transition phase event = some .stopped ↔ phase = .running ∧ event = .shutdown := by
      cases phase <;> cases event <;> simp [transition]

    theorem exited_iff_exit (phase : Phase) (event : Event) :
        transition phase event = some .exited ↔ event = .exit := by
      cases phase <;> cases event <;> simp [transition]

    theorem transition_never_returns_fresh (phase : Phase) (event : Event) :
        transition phase event ≠ some .fresh := by
      cases phase <;> cases event <;> decide

    theorem rejected_iff_no_valid_predecessor (phase : Phase) (event : Event) :
        transition phase event = none ↔ event ≠ .exit ∧
          (phase ≠ .fresh ∨ event ≠ .initialize) ∧
          (phase ≠ .ready ∨ event ≠ .initialized) ∧
          (phase ≠ .running ∨ (event ≠ .request ∧ event ≠ .shutdown)) := by
      cases phase <;> cases event <;> decide

    def requestAllowed (phase : Phase) : Bool :=
      (transition phase .request).isSome

    theorem ordinary_requests_require_running (phase : Phase) :
        requestAllowed phase = true ↔ phase = .running := by
      cases phase <;> decide

    theorem rejects_before_initialize_and_after_shutdown :
        requestAllowed .fresh = false ∧ requestAllowed .stopped = false := by decide

    inductive Reply where
      | finished | cancelled
      deriving DecidableEq, Repr

    def completeOrCancel (responded cancelled : Bool) : Option Reply :=
      if responded then none
      else if cancelled then some .cancelled else some .finished

    theorem first_claim_wins (responded cancelled : Bool) :
        (completeOrCancel responded cancelled).isSome = !responded := by
      cases responded <;> cases cancelled <;> decide

    theorem cancellation_iff_pending_and_cancelled (responded cancelled : Bool) :
        completeOrCancel responded cancelled = some .cancelled ↔
          responded = false ∧ cancelled = true := by
      cases responded <;> cases cancelled <;> decide

    theorem normal_completion_iff_pending_and_uncancelled (responded cancelled : Bool) :
        completeOrCancel responded cancelled = some .finished ↔
          responded = false ∧ cancelled = false := by
      cases responded <;> cases cancelled <;> decide

    theorem racing_claims_reply_once (first second : Bool) :
        ((completeOrCancel false first).isSome.toNat +
          (completeOrCancel (completeOrCancel false first).isSome second).isSome.toNat) = 1 := by
      cases first <;> cases second <;> decide
    "#
}

pub use proved::{Event, Phase, Reply, request_allowed, transition};

#[derive(Default)]
pub struct Request(AtomicBool);

impl Request {
    pub fn claim(&self, cancelled: bool) -> Option<Reply> {
        let responded = self.0.swap(true, Ordering::Relaxed);
        proved::complete_or_cancel(responded, cancelled)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::thread;

    use super::*;

    #[test]
    fn completion_and_cancellation_race_for_one_response() {
        let request = Request::default();
        let barrier = Barrier::new(2);
        thread::scope(|scope| {
            let cancellation = scope.spawn(|| {
                barrier.wait();
                request.claim(true)
            });
            barrier.wait();
            let completion = request.claim(false);
            let cancellation = cancellation.join().unwrap();
            assert!(matches!(
                (completion, cancellation),
                (None, Some(Reply::Cancelled)) | (Some(Reply::Finished), None)
            ));
        });
    }
}
