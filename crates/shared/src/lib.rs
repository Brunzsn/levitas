//! Single-allocation refcounted storage primitives for compound values.
//!
//! This crate isolates the small amount of unsafe pointer/layout code needed
//! to store a reference-counted value and its elements in one allocation:
//!
//! - [`SharedVec<T>`]: growable copy-on-write vector with either inline
//!   fixed-capacity storage (the normal construction path: one allocation
//!   for the header and all elements) or a heap-owned `Vec<T>` buffer
//!   (the compatibility/mutation path, preserving caller capacity).
//! - [`SharedArray<H, T>`]: fixed-length refcounted array with attached
//!   metadata `H`, optional weak handles, and inline elements; used for
//!   record and enum payloads.
//!
//! The public surface is safe; all invariants are enforced internally.

#![allow(unsafe_code)]

pub mod array;
pub mod vec;

pub use array::{SharedArray, WeakSharedArray};
pub use vec::SharedVec;
