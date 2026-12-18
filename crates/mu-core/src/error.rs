use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("{0}")]
    Usage(String),

    #[error("{0}")]
    Auth(String),

    #[error("{0}")]
    Provider(String),

    #[error("{0}")]
    Network(String),

    #[error("{0}")]
    Io(String),

    #[error("interrupted")]
    Interrupted,
}

impl CoreError {
    pub fn exit_code(&self) -> i32 {
        match self {
            CoreError::Usage(_) => 2,
            CoreError::Auth(_) => 3,
            CoreError::Interrupted => 130,
            CoreError::Provider(_) | CoreError::Network(_) | CoreError::Io(_) => 1,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            CoreError::Usage(_) => "usage",
            CoreError::Auth(_) => "auth",
            CoreError::Provider(_) => "provider",
            CoreError::Network(_) => "network",
            CoreError::Io(_) => "io",
            CoreError::Interrupted => "interrupted",
        }
    }
}

impl From<std::io::Error> for CoreError {
    fn from(err: std::io::Error) -> Self {
        CoreError::Io(err.to_string())
    }
}
