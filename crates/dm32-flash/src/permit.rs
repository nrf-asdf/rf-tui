//! Permission to write the program flash: the one thing [`crate::stub::StubWriter::new`] takes.
//!
//! Built as stage 4's `dm32_proto::guard::WritePermit` (whose docs give the layers and what they do not stop): the
//! only shipped constructor takes a [`FlashGatesPassed`] value, `FlashGatesPassed` is an `unsafe trait`, the crates'
//! lints keep `unsafe` out of every file but a named few, and `dm32-proto/tests/permit_callers.rs` fails if
//! `FlashPermit::new` or an implementation of `FlashGatesPassed` turns up outside `crates/rf-tui/src/gates/flash.rs`
//! (the flash gates, the one minting site) or if the tests' token, `FlashPermit::for_test` (feature `test-util`), is
//! named in shipped code or by a target that names a real port. A careless caller is stopped; a determined one is
//! made to do it in a diff a reviewer sees.
//!
//! ```compile_fail
//! // the field is private: no permit by hand
//! let p = dm32_flash::permit::FlashPermit { _sealed: () };
//! ```

use std::fmt;

/// The proof a [`FlashPermit`] is minted from: a value of a type that implements this exists only once every flash
/// gate has passed (image and manifest checks, codec slot, backup, plan, typed confirmation).
///
/// # Safety
///
/// Not memory safety: radio safety. Implement it only for a private type that `crates/rf-tui/src/gates/flash.rs`
/// constructs after all the flash gates passed, and nowhere else; tests use `FlashPermit::for_test` (feature
/// `test-util`) instead.
#[allow(unsafe_code)] // declaring it, which is the point; implementing it is what the lints fence
pub unsafe trait FlashGatesPassed {}

/// Permission to build one [`crate::stub::StubWriter`]. Not `Clone`, not `Copy`, no `Default`: consumed by
/// `StubWriter::new`, so one pass through the gates buys one write session.
#[must_use = "a permit does nothing until a StubWriter is built with it"]
pub struct FlashPermit {
    _sealed: (),
}

impl FlashPermit {
    /// Mint a permit from the gates' proof. Only the flash gates may call this (see the module docs).
    pub fn new<G: FlashGatesPassed>(proof: G) -> Self {
        drop(proof);
        Self { _sealed: () }
    }

    /// The tests' token: a permit no gate passed. Feature `test-util` only; never named in shipped code, and only by
    /// test targets that open no port (`dm32-proto/tests/permit_callers.rs`).
    #[cfg(feature = "test-util")]
    pub fn for_test() -> Self {
        Self { _sealed: () }
    }
}

impl fmt::Debug for FlashPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FlashPermit")
    }
}
