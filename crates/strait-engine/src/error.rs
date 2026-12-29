// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Why the engine stopped, typed so that a caller can tell the causes apart.

use std::fmt;

use strait_sdk::model::Visibility;
use strait_sdk::protocol::{AccountRole, Namespace, NamespaceKind, Outcome, Side};
use strait_sdk::wire::Crash;

use crate::address::AddressError;
use crate::pacing::budget::Account;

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
    /// The other end of `strait connector serve` stopped speaking the protocol.
    #[error("serving the connector: {0}")]
    Served(Crash),
    /// An address that names no single repository: a usage error.
    #[error("{0}")]
    Address(#[from] AddressError),
    #[error("{0}")]
    Connector(#[from] ConnectorError),
    /// A namespace a probe refused, or found no longer there: the sync changes nothing.
    #[error("{0}")]
    Namespace(#[from] NamespaceError),
    /// A credential that resolves to another account than the one recorded: `run` stops
    /// until a person accepts it (CLI-14). Accounts are named by their ids, never by login.
    #[error(
        "credentials.{credential} now resolves to another account ({found}, not {recorded}): \
         nothing was changed. {}", what_to_do(credential, refused.as_deref(), *waits)
    )]
    AccountChanged {
        credential: String,
        recorded: Account,
        found: Account,
        /// Why the namespace takes no such account, where accepting it would be no use.
        refused: Option<Box<NamespaceError>>,
        /// Whether the state holds the new account, for a person to accept: once `run`
        /// stopped for it.
        waits: bool,
    },
    /// A GitHub App whose installation gives no token until a person does something.
    #[error("credentials.{credential}: {error}")]
    App { credential: String, error: AppError },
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

/// Why a GitHub App gets no installation token (ADR 0010), with what a person can check.
/// It never quotes the forge's answer.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("reading its private_key_file: {0}")]
    KeyFile(std::io::Error),
    #[error("its private_key_file isn't an RSA private key in PEM form")]
    Key,
    #[error("the forge refused the App an installation token ({0}): {hint}", hint = hint(*.0))]
    Refused(u16),
    #[error("the forge's answer to the App is unreadable: {0}")]
    Unreadable(strait_sdk::protocol::Unreadable),
}

/// What a person does about a credential that is another account now: put the former one
/// back, or accept the new one, unless its namespace takes no such account.
fn what_to_do(credential: &str, refused: Option<&NamespaceError>, waits: bool) -> String {
    let first = if waits {
        ""
    } else {
        ", once `strait run` stopped for it"
    };
    match refused {
        Some(refused) => format!("Put its former account's token back: {refused}"),
        None => format!(
            "Put its former account's token back, or accept the new one with \
             `strait credential accept {credential}`{first}"
        ),
    }
}

/// What a status GitHub refuses an App with means.
fn hint(status: u16) -> &'static str {
    match status {
        401 => "check app_id and private_key_file, and this machine's clock",
        403 => "check that its installation isn't suspended",
        404 => "check installation_id, and that the App is still installed",
        _ => "check app_id, installation_id and private_key_file",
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
    Keys,
    Read,
    Actors,
    CursorNow,
    ReadCopy,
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
            ConnectorOperation::Keys => "keys",
            ConnectorOperation::Read => "read",
            ConnectorOperation::Actors => "actors",
            ConnectorOperation::CursorNow => "cursor_now",
            ConnectorOperation::ReadCopy => "read_copy",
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
    /// The configured login names another namespace than the one the state knows by the key,
    /// `known`, an organization or a group under its recorded login (CLI-12).
    NotTheKnown {
        at: ConfiguredNamespace,
        known: String,
    },
    /// The namespace's instance is of a kind that isn't read, or isn't written.
    OtherSide {
        at: ConfiguredNamespace,
        kind: String,
    },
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
    /// there (FJ-6, GL-7).
    NoRole {
        at: ConfiguredNamespace,
        role: Option<Box<AccountRole>>,
    },
    /// An organization destination whose account can't change a repository's visibility for
    /// want of Owner, under a ceiling that lets replicas be more than private (GL-7).
    NoOwner {
        at: ConfiguredNamespace,
        ceiling: Visibility,
        role: Option<Box<AccountRole>>,
    },
    /// A destination whose account can't push to a replica it already has (FJ-6).
    NoPush {
        at: ConfiguredNamespace,
        replica: String,
        role: Option<Box<AccountRole>>,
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
            NamespaceError::NotTheKnown { at, known } => write!(
                f,
                "{at} isn't the namespace the state knows by this key, {known}: a known key \
                 can't name another namespace. Put it back, or give the other namespace a key of \
                 its own"
            ),
            NamespaceError::OtherSide { at, kind } => {
                let only = match at.side {
                    Side::Source => "destination",
                    Side::Destination => "source",
                };
                write!(f, "{}: a {kind:?} instance is only a {only}", at.key)
            }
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
            NamespaceError::NoRole { at, role } => write!(
                f,
                "{at}: the account is no Owner of the organization and may create no \
                 repository in it{}; nothing but narrowings was written",
                needed_and_held(role)
            ),
            NamespaceError::NoOwner { at, ceiling, role } => {
                let held = role.as_ref().and_then(|role| role.held.as_deref());
                let held = held.map_or(String::new(), |held| format!(", and its role is {held}"));
                write!(
                    f,
                    "{at}: ceiling = \"{ceiling}\" needs an account that can change a \
                     repository's visibility, an Owner of the organization{held}: make it an \
                     Owner, or set ceiling = \"private\"; nothing was written"
                )
            }
            NamespaceError::NoPush { at, replica, role } => write!(
                f,
                "{at}: the account can't push to {replica}, a replica it already has{}; \
                 nothing but narrowings was written",
                needed_and_held(role)
            ),
        }
    }
}

impl std::error::Error for NamespaceError {}

/// The least role a refusal asks for and the one the account has, where the probe named
/// them (SCOPE-3).
fn needed_and_held(role: &Option<Box<AccountRole>>) -> String {
    match role {
        Some(role) => {
            let needed = &role.needed;
            let held = role.held.as_deref().unwrap_or("none");
            format!(": that takes {needed} or higher, and its role is {held}")
        }
        None => String::new(),
    }
}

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

impl ConfiguredNamespace {
    /// The source of the sync `sync`.
    pub(crate) fn source(sync: &str, namespace: Namespace) -> Self {
        ConfiguredNamespace {
            side: Side::Source,
            key: format!("syncs.{sync}.source"),
            namespace,
        }
    }

    /// The destination `name` of the sync `sync`.
    pub(crate) fn destination(sync: &str, name: &str, namespace: Namespace) -> Self {
        ConfiguredNamespace {
            side: Side::Destination,
            key: format!("syncs.{sync}.destinations.{name}"),
            namespace,
        }
    }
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
    /// A starter file goes nowhere a file is already (CLI-3).
    #[error("{} exists already, and is left as it is", .0.display())]
    Exists(std::path::PathBuf),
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
    #[error(
        "a github-app credential sets app_id, installation_id and private_key_file, and no \
         token_file or token_env"
    )]
    AppKeys,
    #[error("app_id, installation_id and private_key_file are for a github-app credential")]
    NotAnApp,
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
    #[error(
        "scratch_namespace {0:?} isn't a namespace outside every source and destination of the \
         syncs, where Strait may write its proofs"
    )]
    ScratchNamespace(String),
    #[error("a user namespace on a GitLab destination isn't supported yet; use a group with org")]
    GitLabUser,
    #[error(
        "a Codeberg destination must set ceiling = \"public\": Strait publishes there only \
         when told to"
    )]
    CodebergCeiling,
    /// An instance the state knows that the file no longer has (CLI-12).
    #[error(
        "the state knows this instance, and what Strait copied names it by this id: it can't be \
         renamed or removed. Put it back; its url may change"
    )]
    KnownInstance,
    /// A sync or a destination the state knows that the file has under another key.
    #[error(
        "the state knows it by this key, and {0} takes up its namespace: a known key can't be \
         renamed. Put the former key back"
    )]
    KnownKey(String),
    /// A sync or a destination the state knows that names another namespace, with the one it
    /// had.
    #[error(
        "the state knows it as {0}: a known key can't name another namespace. Put it back, or \
         give the other namespace a key of its own"
    )]
    KnownNamespace(String),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> ConfiguredNamespace {
        ConfiguredNamespace {
            side: Side::Destination,
            key: "syncs.main.destinations.lab".into(),
            namespace: Namespace {
                kind: NamespaceKind::Organization,
                login: "acme".into(),
            },
        }
    }

    fn role(held: Option<&str>, needed: &str) -> Option<Box<AccountRole>> {
        Some(Box::new(AccountRole {
            held: held.map(str::to_string),
            needed: needed.into(),
        }))
    }

    /// SCOPE-3, GL-7: a destination refused for its account's role names it, and the one it
    /// takes.
    #[test]
    fn a_refusal_for_a_role_names_it_and_the_one_needed() {
        let no_role = |role| NamespaceError::NoRole { at: at(), role }.to_string();
        let no_push = |role| {
            let replica = "acme/widgets".to_string();
            let at = at();
            NamespaceError::NoPush { at, replica, role }.to_string()
        };
        let no_owner = |role| {
            let ceiling = Visibility::Public;
            let at = at();
            NamespaceError::NoOwner { at, ceiling, role }.to_string()
        };
        let lab = "syncs.main.destinations.lab (org \"acme\")";
        assert_eq!(
            no_role(role(Some("Reporter"), "Maintainer")),
            format!(
                "{lab}: the account is no Owner of the organization and may create no \
                 repository in it: that takes Maintainer or higher, and its role is Reporter; \
                 nothing but narrowings was written"
            )
        );
        assert!(no_role(role(None, "Maintainer")).contains("and its role is none;"));
        assert_eq!(
            no_push(role(Some("Read"), "Write")),
            format!(
                "{lab}: the account can't push to acme/widgets, a replica it already has: that \
                 takes Write or higher, and its role is Read; nothing but narrowings was written"
            )
        );
        assert_eq!(
            no_owner(role(Some("Maintainer"), "Maintainer")),
            format!(
                "{lab}: ceiling = \"public\" needs an account that can change a repository's \
                 visibility, an Owner of the organization, and its role is Maintainer: make it \
                 an Owner, or set ceiling = \"private\"; nothing was written"
            )
        );
        // A connector that names no role leaves the refusal without one.
        for refusal in [no_role(None), no_push(None), no_owner(None)] {
            assert!(!refusal.contains("its role is"), "{refusal}");
        }
    }
}
