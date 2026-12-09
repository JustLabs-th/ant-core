//! The worker link (`ant-queen/docs/worker-link.md`): the frames ant-worker and ant-drones exchange through
//! ant-queen, and the numbering each side keeps within a session. Plain data, shared by both halves so neither
//! keeps its own copy of the protocol.

pub mod frame;
pub mod sequence;
