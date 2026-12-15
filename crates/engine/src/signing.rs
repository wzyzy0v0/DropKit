//! Package signing interface (reserved).
//!
//! Authenticode signing currently conflicts with the package footer
//! (see docs/包格式.md), so no real signer exists yet. This trait fixes
//! the signature a future implementation (Phase 5) will fill in, and
//! [`NoopSigner`] is the empty implementation used until then.

use std::path::Path;

use crate::error::Result;

/// Signs / verifies a built setup package file.
pub trait Signer {
    /// Sign the package at `package` in place.
    fn sign(&self, package: &Path) -> Result<()>;
    /// Verify the package at `package`. `Ok(true)` = signature present
    /// and valid, `Ok(false)` = unsigned or not verifiable by this
    /// signer, `Err` = verification itself failed.
    fn verify(&self, package: &Path) -> Result<bool>;
}

/// Empty signer: signing is a no-op, verification reports "unsigned".
/// Packages are currently distributed unsigned (documented limitation).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSigner;

impl Signer for NoopSigner {
    fn sign(&self, _package: &Path) -> Result<()> {
        Ok(())
    }
    fn verify(&self, _package: &Path) -> Result<bool> {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noop_signer_is_empty() {
        let signer = NoopSigner;
        assert!(signer.sign(Path::new("setup.exe")).is_ok());
        assert!(!signer.verify(Path::new("setup.exe")).unwrap());
    }
}
