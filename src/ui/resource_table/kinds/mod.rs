//! [`TableRow`](super::TableRow) impls: columns, cells, sorting and filters
//! per kind, grouped like the sidebar.

mod cluster;
mod config;
mod dynamic;
mod network;
mod storage;
mod workloads;

pub use dynamic::dynamic_columns;
