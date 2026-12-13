//! Which firmware's codeplug dialect a model speaks. The two families share the image layout and differ in the
//! interpretation of some records (kind and system registries, NXDN and P25 blocks, the key store, a few record
//! extras, the settings area's extras, validation, CSV and the merge policy).
//!
//! The family is a **required** argument wherever an image is interpreted: there is deliberately no `Default`, so a
//! caller that forgot to choose does not compile.
//!
//! ```compile_fail,E0061
//! use dm32_codeplug::{image::Image, model::decode};
//! let _ = decode(&Image::blank());
//! ```
//!
//! `Upstream` is upstream RadioFoundry's editor at dd35ee19e (site/static/js), held to its own goldens
//! (conformance/codeplug-upstream); `Fork` is the fork's web app at c33a716.

/// A firmware family: the fork (`Fork`) or upstream RadioFoundry (`Upstream`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Fork,
    Upstream,
}
