//! The worker link (`ant-queen/docs/worker-link.md`): the frames ant-worker and ant-drones exchange through
//! ant-queen, and the numbering each side keeps within a session. Plain data, shared by both halves so neither
//! keeps its own copy of the protocol. Also where queen is on a machine (`queen_file`), which both halves read.

pub mod frame;
pub mod queen_file;
pub mod sequence;
