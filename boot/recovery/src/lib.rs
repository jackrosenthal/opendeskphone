//! The loaders' recovery over TFTP.  [`run`] fetches a file through a
//! [`Net`], and the loader's [`Phone`] checks and installs the file, shows
//! each [`View`], e.g., with [`draw`], and drives a light.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod error;
mod flow;
mod net;
mod view;

pub use error::Error;
pub use flow::{Phone, run};
pub use net::{Link, LinkChanged, Net};
pub use view::{Progress, Step, Style, View, draw};
