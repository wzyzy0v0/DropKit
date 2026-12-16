use std::fmt;
use std::io;

/// Process exit codes. This is a public contract: never renumber.
/// Silent failure must always exit non-zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCode {
    Success = 0,
    GenericFailure = 1,
    InvalidArgs = 2,
    ElevationFailed = 3,
    PayloadCorrupt = 4,
    RolledBack = 5,
    DowngradeRefused = 6,
    DependencyUnmet = 7,
    DriftDetected = 8,
    HookFailed = 9,
    IntegrationFailed = 10,
    RestartRequired = 3010,
}

#[derive(Debug)]
pub enum Error {
    InvalidArgs(String),
    Config(Vec<String>),
    Elevation(String),
    Payload(String),
    Install(String),
    Downgrade {
        installed: String,
        offered: String,
    },
    Dependency(String),
    /// `/verify` found drift, or repair left items unrepaired.
    Drift(String),
    /// A configured hook failed or timed out without ignore_failure.
    Hook {
        code: String,
        message: String,
    },
    /// PATH/service/firewall integration failed (rolled back).
    Integration(String),
    Io(io::Error),
}

impl Error {
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Error::InvalidArgs(_) | Error::Config(_) => ExitCode::InvalidArgs,
            Error::Elevation(_) => ExitCode::ElevationFailed,
            Error::Payload(_) => ExitCode::PayloadCorrupt,
            Error::Install(_) => ExitCode::RolledBack,
            Error::Downgrade { .. } => ExitCode::DowngradeRefused,
            Error::Dependency(_) => ExitCode::DependencyUnmet,
            Error::Drift(_) => ExitCode::DriftDetected,
            Error::Hook { .. } => ExitCode::HookFailed,
            Error::Integration(_) => ExitCode::IntegrationFailed,
            Error::Io(_) => ExitCode::GenericFailure,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidArgs(m) => write!(f, "invalid arguments: {m}"),
            Error::Config(errs) => {
                writeln!(f, "invalid configuration:")?;
                for e in errs {
                    writeln!(f, "  - {e}")?;
                }
                Ok(())
            }
            Error::Elevation(m) => write!(f, "elevation failed: {m}"),
            Error::Payload(m) => write!(f, "payload error: {m}"),
            Error::Install(m) => write!(f, "install failed (rolled back): {m}"),
            Error::Downgrade { installed, offered } => write!(
                f,
                "downgrade refused: installed {installed}, package is {offered} (use /allow-downgrade to force)"
            ),
            Error::Dependency(m) => write!(f, "dependency unmet: {m}"),
            Error::Drift(m) => write!(f, "drift detected: {m}"),
            Error::Hook { message, .. } => write!(f, "hook failed: {message}"),
            Error::Integration(m) => write!(f, "system integration failed (rolled back): {m}"),
            Error::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
