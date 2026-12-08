# block (compat patch)

Vendored from `block` 0.1.6 with a minimal fix: `_NSConcreteStackBlock`
uses an inhabited zero-sized `#[repr(C)]` struct instead of an empty enum,
so newer Rust no longer emits the uninhabited-static future-incompat warning
(rust-lang/rust#74840). Only the symbol address is used; ABI is unchanged.
