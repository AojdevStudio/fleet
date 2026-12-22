//! Property tests for the scheduler's invariants, numbered as in `docs/SCHEDULER.md`.
//!
//! `check` states each invariant once, as a function over a decision, a view or a run.
//! `generate` builds machines, jobs and views. `run` builds event sequences and drives a
//! scheduler through them. The `*_props` modules drive the checkers
//! with generated input. `planted` hands each checker a planted bug and asserts it is caught.
//! `model_traces` replays the counterexamples of the TLA+ quarantine model.
//!
//! The committed case counts are bounded. `PROPTEST_CASES` overrides them for a deeper run.

mod check;
mod fixture;
mod generate;
mod model_traces;
mod place_props;
mod planted;
mod run;
mod scheduler_props;
