//! mode_am.js: kind 5, a receive-only channel with no parameter block and no target.
use super::bytes::grow;
use super::{KindCodec, Params, Problem};
use crate::records::Channel;

pub struct Am;

impl KindCodec for Am {
    fn id(&self) -> u8 {
        5
    }
    fn own_freqs(&self) -> bool {
        true
    }
    fn default_tx(&self) -> bool {
        false
    }
    fn new_params(&self) -> Params {
        Params::Am {}
    }
    fn decode(&self, _b: &[u8]) -> Params {
        Params::Am {}
    }
    fn encode(&self, _p: &Params, prev: Option<&[u8]>) -> Vec<u8> {
        grow(prev, 0)
    }
    fn validate(&self, _ch: &Channel, _p: &Params, _out: &mut Vec<Problem>) {}
}
