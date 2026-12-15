//! Authenticode signing of built packages.
//!
//! The package footer is not at the end of a signed file: signtool
//! appends the certificate table after it (with up to 7 bytes of
//! alignment padding before the table). `Package::open` therefore
//! locates the footer relative to the PE security directory
//! (`IMAGE_DIRECTORY_ENTRY_SECURITY`), falling back to the file end
//! for unsigned packages, so a signed package installs exactly like
//! an unsigned one. Signing itself is delegated to an external
//! signtool with a certificate the publisher supplies; DropKit
//! bundles no certificate and never pretends to sign without one.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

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

/// Certificate table location `(file offset, size)` from the PE
/// security directory, when the image is signed. The security
/// directory's "virtual address" is a file offset, unlike every
/// other data directory. Returns `None` for non-PE data, unsigned
/// images and implausible values.
pub fn authenticode_table(header: &[u8], file_len: u64) -> Option<(u64, u64)> {
    let u16_at = |off: usize| -> Option<u16> {
        header
            .get(off..off + 2)
            .map(|b| u16::from_le_bytes(b.try_into().unwrap()))
    };
    let u32_at = |off: usize| -> Option<u32> {
        header
            .get(off..off + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    if header.get(0..2) != Some(b"MZ") {
        return None;
    }
    let pe_off = u32_at(0x3c)? as usize;
    if header.get(pe_off..pe_off + 4) != Some(b"PE\0\0") {
        return None;
    }
    let optional = pe_off + 4 + 20;
    let dirs = match u16_at(optional)? {
        0x10b => optional + 96,
        0x20b => optional + 112,
        _ => return None,
    };
    let security = dirs + 4 * 8;
    let offset = u32_at(security)? as u64;
    let size = u32_at(security + 4)? as u64;
    if offset == 0 || size < 8 || offset >= file_len || offset + size > file_len {
        return None;
    }
    Some((offset, size))
}

/// Signer backed by Microsoft's signtool. Exactly one of
/// `cert_thumbprint` (certificate store) or `cert_file` (`.pfx`)
/// must be set; the `.pfx` password is read from the environment
/// variable named by `cert_password_env` at sign time.
#[derive(Debug, Clone)]
pub struct SigntoolSigner {
    pub signtool: PathBuf,
    pub cert_thumbprint: Option<String>,
    pub cert_file: Option<PathBuf>,
    pub cert_password_env: String,
    pub timestamp_url: Option<String>,
    pub description: Option<String>,
}

impl Default for SigntoolSigner {
    fn default() -> Self {
        SigntoolSigner {
            signtool: PathBuf::from(if cfg!(windows) {
                "signtool.exe"
            } else {
                "signtool"
            }),
            cert_thumbprint: None,
            cert_file: None,
            cert_password_env: "DROPKIT_CERT_PASSWORD".into(),
            timestamp_url: None,
            description: None,
        }
    }
}

impl SigntoolSigner {
    fn run(&self, args: &[std::ffi::OsString]) -> Result<std::process::Output> {
        std::process::Command::new(&self.signtool)
            .args(args)
            .output()
            .map_err(|e| {
                Error::Io(std::io::Error::new(
                    e.kind(),
                    format!(
                        "cannot run signtool ({}): {e}; install the Windows SDK or set the signtool path",
                        self.signtool.display()
                    ),
                ))
            })
    }
}

impl Signer for SigntoolSigner {
    fn sign(&self, package: &Path) -> Result<()> {
        if self.cert_thumbprint.is_none() && self.cert_file.is_none() {
            return Err(Error::InvalidArgs(
                "signing needs a certificate: set cert_thumbprint or cert_file".into(),
            ));
        }
        if !package.exists() {
            return Err(Error::InvalidArgs(format!(
                "package to sign does not exist: {}",
                package.display()
            )));
        }
        let mut args: Vec<std::ffi::OsString> = vec!["sign".into(), "/fd".into(), "SHA256".into()];
        if let Some(thumbprint) = &self.cert_thumbprint {
            let clean: String = thumbprint.chars().filter(|c| !c.is_whitespace()).collect();
            args.push("/sha1".into());
            args.push(clean.into());
        }
        if let Some(cert_file) = &self.cert_file {
            args.push("/f".into());
            args.push(cert_file.clone().into_os_string());
            if let Ok(password) = std::env::var(&self.cert_password_env) {
                if !password.is_empty() {
                    args.push("/p".into());
                    args.push(password.into());
                }
            }
        }
        if let Some(url) = &self.timestamp_url {
            args.push("/tr".into());
            args.push(url.clone().into());
            args.push("/td".into());
            args.push("SHA256".into());
        }
        if let Some(description) = &self.description {
            args.push("/d".into());
            args.push(description.clone().into());
        }
        args.push(package.as_os_str().to_os_string());
        let output = self.run(&args)?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stdout);
            let detail = detail.trim().lines().last().unwrap_or("").to_string();
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim().lines().last().unwrap_or("").to_string();
            return Err(Error::Io(std::io::Error::other(format!(
                "signtool sign failed for {}: {detail} {stderr}",
                package.display()
            ))));
        }
        crate::package::Package::open(package).map_err(|e| {
            Error::Payload(format!(
                "signed package {} no longer opens: {e}",
                package.display()
            ))
        })?;
        Ok(())
    }

    fn verify(&self, package: &Path) -> Result<bool> {
        let data = std::fs::read(package)?;
        let header_len = data.len().min(64 * 1024);
        if authenticode_table(&data[..header_len], data.len() as u64).is_none() {
            return Ok(false);
        }
        let output = self.run(&[
            "verify".into(),
            "/pa".into(),
            package.as_os_str().to_os_string(),
        ])?;
        Ok(output.status.success())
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

    #[test]
    fn signtool_signer_requires_certificate() {
        let signer = SigntoolSigner::default();
        assert!(signer.sign(Path::new("setup.exe")).is_err());
    }

    #[test]
    fn authenticode_table_parsing() {
        let mut pe = vec![0u8; 0x200];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        let optional = 0x80 + 4 + 20;
        pe[optional..optional + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        let security = optional + 112 + 4 * 8;
        pe[security..security + 4].copy_from_slice(&4096u32.to_le_bytes());
        pe[security + 4..security + 8].copy_from_slice(&1024u32.to_le_bytes());
        assert_eq!(authenticode_table(&pe, 8192), Some((4096, 1024)));
        assert_eq!(authenticode_table(&pe, 4096), None);
        assert_eq!(authenticode_table(&[0u8; 512], 8192), None);
        pe[security..security + 8].copy_from_slice(&[0u8; 8]);
        assert_eq!(authenticode_table(&pe, 8192), None);
    }
}
