// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Why the engine stopped, typed so that a caller can tell the causes apart.

use std::fmt;

use strait_sdk::protocol::{Namespace, NamespaceKind, Outcome, Side};

use crate::address::AddressError;

/// Why the engine stopped.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("configuration: {0}")]
    Config(#[from] ConfigError),
    #[error(
        "another Strait process holds the data directory's lock ({0}); one process writes a deployment's state"
    )]
    AlreadyRunning(std::path::PathBuf),
    #[error("the sync state: {0}")]
    Store(#[from] rusqlite::Error),
    /// A state a later release migrated, which this one can't read safely.
    #[error(
        "the sync state is version {found}, from a newer Strait: this one reads up to version {known}"
    )]
    NewerState { found: i64, known: usize },
    #[error("the sync log: {0}")]
    Log(rusqlite::Error),
    /// A command's arguments that name nothing it can act on.
    #[error("{0}")]
    Usage(String),
    /// An address that names no single repository: a usage error.
    #[error("{0}")]
    Address(#[from] AddressError),
    #[error("{0}")]
    Connector(#[from] ConnectorError),
    /// A namespace a probe refused, or found no longer there: the sync changes nothing.
    #[error("{0}")]
    Namespace(#[from] NamespaceError),
    #[error("git: {0}")]
    Git(#[from] GitError),
    #[error("{context}: {source}")]
    Io {
        context: String,
        source: std::io::Error,
    },
    #[error("{0} failures during the run; see the log above")]
    Failures(usize),
    /// A command that deletes something wasn't confirmed: nothing was deleted (CLI-21).
    #[error("not confirmed: nothing was deleted")]
    NotConfirmed,
}

impl Error {
    pub(crate) fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> Error {
        let context = context.into();
        move |source| Error::Io { context, source }
    }
}

/// What went wrong with Git: a command that failed, a Git Strait can't use, or a replica
/// whose refs aren't what Strait expected.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// A command that failed, with Git's own complaint: its `fatal:` and `error:` lines,
    /// never the forge's words.
    #[error("{what}: {complaint}")]
    Failed {
        what: &'static str,
        complaint: String,
    },
    #[error("{what}: the output isn't UTF-8")]
    NotUtf8 { what: &'static str },
    #[error("{what}: an unexpected answer")]
    UnexpectedAnswer { what: &'static str },
    #[error("write the empty tree")]
    EmptyTree,
    /// `git --version` answered something else than a version.
    #[error("an unknown version: {0}")]
    UnknownVersion(String),
    #[error("Strait needs git {}.{} or later, found {found}", .needs.0, .needs.1)]
    TooOld { needs: (u32, u32), found: String },
    /// The replica's `refs/strait/replica` names another repository (GIT-20).
    #[error("the replica holds another repository marker than this repository's")]
    MarkerOfAnother,
    /// The destination refused the repository marker, with Git's summary of why.
    #[error("the repository marker was refused: {summary}")]
    MarkerRefused { summary: String },
    /// A ref moved on the replica while its tip was being kept (GIT-13).
    #[error("{name} moved on the replica while its tip was being kept")]
    TipMoved { name: String },
    #[error("{kept} already exists on the replica")]
    KeptTipExists { kept: String },
}

/// A connector operation that failed, with the outcome it answered instead of a result
/// (PROTO-27). An outcome carries no forge's text.
#[derive(Debug, thiserror::Error)]
#[error("{operation}: {outcome}")]
pub struct ConnectorError {
    pub operation: ConnectorOperation,
    pub outcome: Outcome,
}

/// A connector operation, as the protocol names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectorOperation {
    Detect,
    List,
    Read,
    CursorNow,
    Write,
    Parse,
    Compose,
    UrlOf,
    GitRemote,
    DerivePath,
}

impl fmt::Display for ConnectorOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ConnectorOperation::Detect => "detect",
            ConnectorOperation::List => "list",
            ConnectorOperation::Read => "read",
            ConnectorOperation::CursorNow => "cursor_now",
            ConnectorOperation::Write => "write",
            ConnectorOperation::Parse => "parse",
            ConnectorOperation::Compose => "compose",
            ConnectorOperation::UrlOf => "url_of",
            ConnectorOperation::GitRemote => "git_remote",
            ConnectorOperation::DerivePath => "derive_path",
        })
    }
}

/// A namespace of a sync that a probe or a sweep refused, or found no longer there: the
/// sync changes nothing (GH-9, FJ-6, ADR 0017).
#[derive(Debug)]
pub enum NamespaceError {
    /// The probe didn't answer.
    NotProbed(ConfiguredNamespace, Outcome),
    /// The probe found no namespace by the configured login.
    Unresolved(ConfiguredNamespace),
    /// The sweep found the namespace gone, which is never read as every repository having
    /// vanished (ENG-91).
    Vanished(ConfiguredNamespace),
    /// The sweep answered as another namespace than the one the probe found.
    SweptAnother(ConfiguredNamespace),
    /// The configured login names a namespace of the other kind.
    OtherKind {
        at: ConfiguredNamespace,
        found: NamespaceKind,
    },
    /// A personal namespace reached with another account's credential, a site
    /// administrator's included. The account is named by its id, never its login.
    OtherAccount {
        at: ConfiguredNamespace,
        credential: String,
        account: u64,
    },
    /// An organization destination whose account is no Owner and may create no repository
    /// there (FJ-6).
    NoRole(ConfiguredNamespace),
    /// A destination whose account can't push to a replica it already has (FJ-6).
    NoPush {
        at: ConfiguredNamespace,
        replica: String,
    },
}

impl fmt::Display for NamespaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NamespaceError::NotProbed(at, outcome) => write!(f, "{at} wasn't probed: {outcome}"),
            NamespaceError::Unresolved(at) => {
                write!(f, "{at} doesn't resolve; nothing was changed")
            }
            NamespaceError::Vanished(at) => {
                write!(f, "{at} no longer resolves; nothing was changed")
            }
            NamespaceError::SweptAnother(at) => write!(
                f,
                "{at} answered the sweep as another namespace than the probe's; nothing was \
                 changed"
            ),
            NamespaceError::OtherKind { at, found } => {
                let kind = at.namespace.kind;
                write!(
                    f,
                    "{}: {} names {}, not {}: name it with {}",
                    at.key,
                    kind.config_key(),
                    with_article(*found),
                    with_article(kind),
                    found.config_key(),
                )
            }
            NamespaceError::OtherAccount {
                at,
                credential,
                account,
            } => {
                let rule = match at.side {
                    Side::Source => "is read only with that user's own credential",
                    Side::Destination => "is written only with its owner's own credential",
                };
                write!(
                    f,
                    "{at} {rule}, and credentials.{credential} is another account (id {account})"
                )
            }
            NamespaceError::NoRole(at) => write!(
                f,
                "{at}: the account is no Owner of the organization and may create no \
                 repository in it; nothing but narrowings was written"
            ),
            NamespaceError::NoPush { at, replica } => write!(
                f,
                "{at}: the account can't push to {replica}, a replica it already has; \
                 nothing but narrowings was written"
            ),
        }
    }
}

impl std::error::Error for NamespaceError {}

fn with_article(kind: NamespaceKind) -> &'static str {
    match kind {
        NamespaceKind::Organization => "an organization",
        NamespaceKind::User => "a user",
    }
}

/// A namespace of a sync, by the configuration key that names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfiguredNamespace {
    pub side: Side,
    /// `syncs.<key>.source` or `syncs.<key>.destinations.<key>`.
    pub key: String,
    pub namespace: Namespace,
}

/// The namespace as a process log may name it: by its configuration key, and by its login
/// only for an organization. A user's login identifies a person, and a log line never
/// carries one (ADR 0016).
impl fmt::Display for ConfiguredNamespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.namespace.kind {
            NamespaceKind::Organization => {
                write!(f, "{} (org {:?})", self.key, self.namespace.login)
            }
            NamespaceKind::User => write!(f, "{} (user)", self.key),
        }
    }
}

/// Why a configuration, or the command line naming it, was refused.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("no configuration file: pass --config")]
    NoFile,
    #[error("no data directory: pass --data-dir")]
    NoDataDir,
    /// The file isn't TOML, or doesn't match the configuration's shape: the message and the
    /// line only, since TOML's own rendering quotes the line, which may hold an inline secret.
    #[error("{}{message}", .line.map(|line| format!("line {line}: ")).unwrap_or_default())]
    Parse {
        line: Option<usize>,
        message: String,
    },
    /// A key that breaks a rule, by its dotted path (`instances.home.budgets.core`), which
    /// scopes it to an instance, a credential or a sync.
    #[error("{key}: {rule}")]
    Key { key: String, rule: ConfigRule },
}

impl ConfigError {
    pub(crate) fn key(key: impl Into<String>, rule: ConfigRule) -> Self {
        ConfigError::Key {
            key: key.into(),
            rule,
        }
    }
}

/// A rule a configuration key breaks.
#[derive(Debug, thiserror::Error)]
pub enum ConfigRule {
    #[error("no instance {0:?}")]
    NoInstance(String),
    #[error(
        "{0:?} names no repository: a full name, such as \"acme/widgets\", or \"id:\" and a \
         repository id"
    )]
    PathRepository(String),
    #[error("{0:?} isn't a path: a repository name, without a \"/\"")]
    PathName(String),
    #[error("set exactly one of token_file and token_env")]
    OneTokenSource,
    #[error("{0}")]
    Origins(String),
    #[error("a window takes a limit of at least 1 and a period longer than 0")]
    BudgetWindow,
    #[error("initial must be longer than 0, and max no shorter than initial")]
    BackoffSchedule,
    #[error("no credential {0:?}")]
    NoCredential(String),
    #[error("a cycle is never shorter than 1m")]
    Cycle,
    #[error("an interval is never shorter than the cycle")]
    BelowCycle,
    #[error("a duration longer than 0")]
    Positive,
    #[error("a duration of at most 3650d")]
    TooLong,
    #[error("set exactly one of org and user")]
    OneNamespace,
    #[error("a user namespace on a GitLab destination isn't supported yet; use a group with org")]
    GitLabUser,
    #[error(
        "a Codeberg destination must set ceiling = \"public\": Strait publishes there only \
         when told to"
    )]
    CodebergCeiling,
    #[error("the environment variable {0} isn't set")]
    TokenEnvUnset(String),
    #[error("the token is empty")]
    EmptyToken,
    /// No connector in the registry for the instance's kind.
    #[error("no connector for the kind {0:?}")]
    NoConnector(String),
    #[error("a {connector} instance takes no {kind:?} credential")]
    CredentialKind { connector: String, kind: String },
    #[error("a {connector} instance has no bucket {bucket:?}")]
    NoBucket { connector: String, bucket: String },
}
