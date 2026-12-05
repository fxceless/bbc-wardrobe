//! Runtime character model swap and outfit override modules.
//!
//! Both modules are opt-in via environment variables and validate target
//! instruction prologues in the mapped executable before reading or patching
//! any runtime tables.

pub mod model_swap;
pub mod outfit_override;
