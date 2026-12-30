use tokio::sync::oneshot;
use uc_vault::Secret;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    SshKey,
    Certificate,
}

/// A server that is not known yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCheck {
    pub kind: HostKind,
    pub host: String,
    pub port: u16,
    /// Key type, or the reason why a certificate is not trusted.
    pub detail: String,
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskKind {
    Password,
    /// Of this key file.
    Passphrase(String),
    /// Questions of the server, e.g. a one-time code.
    Interactive {
        title: String,
        instructions: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub label: String,
    /// May the typed text be visible?
    pub echo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub kind: AskKind,
    /// `user@host`
    pub target: String,
    pub fields: Vec<Field>,
    /// The previous answer was refused.
    pub retry: bool,
}

/// The user has to sign in on a page of the service.
#[derive(Debug)]
pub struct Browse {
    /// To be opened in the browser.
    pub url: String,
    /// Ends when signing in is over, whatever the result.
    pub done: oneshot::Receiver<()>,
    /// Dropping it before that gives up.
    pub cancel: oneshot::Sender<()>,
}

/// Questions to the user. Called on a background thread and may block.
pub trait Prompter: Send + Sync {
    /// Trust this server and remember it?
    fn trust(&self, host: &HostCheck) -> bool;
    /// One answer per field; `None` cancels the connection.
    fn ask(&self, ask: &Ask) -> Option<Vec<Secret>>;
    fn browse(&self, _: Browse) {}
    /// Remember this for the next time instead of what is there, if that is one
    /// of the `earlier` ones: the user may have signed in elsewhere meanwhile.
    /// The name of the account is empty when it has not changed.
    fn keep(&self, _earlier: &[Secret], _token: &Secret, _account: &str) {}
}
