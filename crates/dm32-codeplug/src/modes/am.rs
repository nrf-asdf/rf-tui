//! mode_am.js: kind 5, a receive-only channel with no parameter block and no target.
use super::bytes::grow;
use super::{KindCodec, KindCtx, Params, ParamsMismatch, Problem};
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
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        match p {
            Params::Am {} => Ok(grow(prev, 0)),
            other => Err(ParamsMismatch::new(5, other)),
        }
    }
    fn validate(&self, _ch: &Channel, _p: &Params, _ctx: &KindCtx, _out: &mut Vec<Problem>) {}
}
