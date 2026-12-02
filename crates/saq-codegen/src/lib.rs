//! LLVM backend for Saq.

pub mod abi;
pub mod layout;
pub mod link;
pub mod llvm;
pub mod subst;

pub use link::{build_executable, compile_object, compile_runtime, link_executable};
pub use llvm::{generate, generate_module, CodegenOutput};
