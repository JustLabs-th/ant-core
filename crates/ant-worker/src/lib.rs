//! ant-worker: the engine on an edge machine. It dials ant-queen and does what a person driving it from
//! ant-drones asks, through the same engine ant-drones uses on a person's own computer.

pub mod backend;
pub mod credential;
pub mod enroll;
pub mod frame;
pub mod link;
pub mod sequence;
pub mod sessions;
