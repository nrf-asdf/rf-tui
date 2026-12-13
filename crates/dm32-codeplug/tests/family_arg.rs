//! The firmware family is a required argument of `decode` and a model remembers it. That `decode(&img)` without one
//! does not compile is the `compile_fail` doctest in `src/family.rs`.

use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{decode, encode};

#[test]
fn family_round_trips() {
    for f in [Family::Fork, Family::Upstream] {
        assert_eq!(decode(&Image::blank(), f).family(), f);
    }
}

/// Upstream behaves as the fork until R2d: the same image encodes to the same bytes under either family.
#[test]
fn upstream_behaves_as_fork_for_now() {
    let img = Image::from_bytes(include_bytes!("../../../conformance/codeplug/corpus.bin"));
    let fork = encode(&decode(&img, Family::Fork)).expect("fork encodes");
    let up = encode(&decode(&img, Family::Upstream)).expect("upstream encodes");
    assert!(fork == up);
}

#[test]
fn a_model_keeps_its_family_through_a_clone_and_an_edit() {
    let mut cp = decode(&Image::blank(), Family::Upstream);
    cp.add_channel(dm32_codeplug::records::Channel::new_js())
        .unwrap();
    assert_eq!(cp.clone().family(), Family::Upstream);
}
