//! The configuration XML of Digium phones and the provisioning servers
//! that configure them: a mutable tree that prints as the stock firmware
//! does, the stock layer merge, and the accounts, codecs, and firmware
//! entries of a merged document.

#![no_std]

extern crate alloc;

pub mod account;
pub mod merge;
pub mod xml;
