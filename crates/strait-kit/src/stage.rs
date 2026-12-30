// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the kit needs done on an instance that no connector does: what a person changes on a
//! source, what a browser sees of a replica, a push, and the deletion of what a run made.
//!
//! A connector's author writes one [`Stage`] for their forge. What it leaves out is
//! [`StageError::Unsupported`], and the parts that need it are reported skipped.

use async_trait::async_trait;
use bytes::Bytes;
use jiff::Timestamp;
use jiff::civil::Date;
use strait_sdk::model::RelationKind;
use strait_sdk::pins::Template;
use strait_sdk::protocol::RepositoryPath;

/// Why something wasn't done on an instance. Both name it in the kit's own words: nothing a
/// forge answered is in one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageError {
    /// This stage doesn't do it, or this forge has no such thing.
    Unsupported(&'static str),
    /// It failed, with the status the forge answered, 0 for none.
    Failed(&'static str, u16),
}

pub type Staged<T> = Result<T, StageError>;

/// What a stage made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Made {
    /// The forge's own key of it, as its connector's origins carry it; empty for a change that
    /// makes nothing.
    pub key: String,
    /// Its number, where it has one.
    pub number: Option<u64>,
}

/// A commit pushed to a repository's default branch, with these files alone, and a tag on it.
#[derive(Debug, Clone, Default)]
pub struct Push<'a> {
    pub files: &'a [(&'a str, &'a str)],
    /// When its author and its committer made it: now for none.
    pub committed_at: Option<Timestamp>,
    pub tag: Option<Tag<'a>>,
}

/// A tag, which moves where it is there already.
#[derive(Debug, Clone, Copy)]
pub struct Tag<'a> {
    pub name: &'a str,
    /// When its tagger made it, for an annotated one; a lightweight one has none.
    pub tagged_at: Option<Timestamp>,
}

/// What a person changes on a source.
#[derive(Debug, Clone, Copy)]
pub enum Change<'a> {
    OpenIssue {
        title: &'a str,
        body: &'a str,
    },
    EditIssue {
        number: u64,
        title: &'a str,
    },
    Comment {
        number: u64,
        body: &'a str,
    },
    CreateLabel {
        name: &'a str,
    },
    CreateMilestone {
        title: &'a str,
        due: Option<Date>,
    },
    CreateRelease {
        tag: &'a str,
    },
    AddAsset {
        /// The release's key.
        release: &'a str,
        file: &'a str,
        content: &'a [u8],
    },
    /// Two issues, as the model has the relation's ends.
    Relate {
        kind: RelationKind,
        from: u64,
        to: u64,
    },
    /// A comment that embeds a file uploaded for it.
    Attach {
        number: u64,
        file: &'a str,
        content: &'a [u8],
    },
    /// To another name in the same namespace.
    Rename {
        to: &'a str,
    },
    Archive,
    MakePrivate,
    /// To another repository of the same namespace.
    TransferIssue {
        number: u64,
        to: &'a str,
    },
    DeleteIssue {
        number: u64,
    },
    /// To another namespace.
    Transfer {
        to: &'a str,
    },
}

/// What a link serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub status: u16,
    pub content: Bytes,
}

/// An issue's page as a reader sees it, in HTML: written as the render endpoint writes the same,
/// where a forge has two ways to write one thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub title: String,
    pub body: String,
}

/// An account a source credits, as the case has the connector find it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownAccount {
    pub id: u64,
    pub login: String,
}

/// How many times the workflows of a repository ran, by what started them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Runs {
    pub branches: u64,
    pub tags: u64,
    pub schedules: u64,
}

/// One forge instance, as someone other than its connector acts on it.
#[async_trait]
pub trait Stage: Send + Sync {
    /// The names of every repository of a namespace that isn't already being deleted.
    async fn repositories(&self, namespace: &str) -> Staged<Vec<String>>;

    async fn delete_repository(&self, repository: &RepositoryPath) -> Staged<()>;

    /// Deletes every issue of a repository, which stays: the one of the scratch namespace that a
    /// connector writes its proofs in (KIT-16).
    async fn delete_issues(&self, _repository: &RepositoryPath) -> Staged<()> {
        Err(StageError::Unsupported("the deletion of issues"))
    }

    /// Lets enough time pass that what happened before is out of the window of any cursor read
    /// next.
    async fn settle(&self) {}

    /// Whether to ask again for what the forge made and says isn't there, once a moment passed:
    /// `what`, asked for `asked` times by now. A forge that shows at once what it made, as most,
    /// never has the kit ask twice (KIT-17).
    async fn shows_late(&self, _what: &'static str, _asked: u32) -> bool {
        false
    }

    /// A repository no connector made, public, with every feature on and one commit.
    async fn create_repository(&self, _repository: &RepositoryPath) -> Staged<Made> {
        Err(StageError::Unsupported("a repository's create"))
    }

    async fn push(&self, _repository: &RepositoryPath, _push: Push<'_>) -> Staged<()> {
        Err(StageError::Unsupported("a push"))
    }

    /// Makes a change, and returns what it made.
    async fn change(&self, _repository: &RepositoryPath, _change: Change<'_>) -> Staged<Made> {
        Err(StageError::Unsupported("a person's change"))
    }

    /// What a link serves, to a browser with no session, or with the main credential presented
    /// as the API takes it.
    async fn fetch(&self, _url: &str, _with_credential: bool) -> Staged<Fetched> {
        Err(StageError::Unsupported("a link's download"))
    }

    /// The link to one of a release's files, as the forge documents it, made of what it names.
    /// Where a link holds what the forge chose, it is the one a release's page gives a reader.
    async fn asset_link(
        &self,
        _repository: &RepositoryPath,
        _tag: &str,
        _name: &str,
    ) -> Staged<String> {
        Err(StageError::Unsupported("a release's file"))
    }

    /// What the render endpoint makes of a body, in a repository.
    async fn render(&self, _repository: &RepositoryPath, _text: &str) -> Staged<String> {
        Err(StageError::Unsupported("a render endpoint"))
    }

    /// An issue's page.
    async fn page(&self, _repository: &RepositoryPath, _number: u64) -> Staged<Page> {
        Err(StageError::Unsupported("an issue's page"))
    }

    /// The names of a repository's labels, as the forge holds them.
    async fn labels(&self, _repository: &RepositoryPath) -> Staged<Vec<String>> {
        Err(StageError::Unsupported("a repository's labels"))
    }

    /// Whether the forge keeps a topic sent to it as it is, which a connector may leave out
    /// before sending it.
    async fn keeps_topic(&self, _repository: &RepositoryPath, _topic: &str) -> Staged<bool> {
        Err(StageError::Unsupported("a topic's write"))
    }

    /// Whether the forge takes a lock that gives no reason.
    async fn locks_without_reason(
        &self,
        _repository: &RepositoryPath,
        _number: u64,
    ) -> Staged<bool> {
        Err(StageError::Unsupported("an issue's lock"))
    }

    /// The reason a lock shows on an issue.
    async fn lock_reason(
        &self,
        _repository: &RepositoryPath,
        _number: u64,
    ) -> Staged<Option<String>> {
        Err(StageError::Unsupported("a lock's reason"))
    }

    /// A workflow that runs on a push of a branch, on a push of a tag and on a schedule: its
    /// path and its text.
    fn workflow(&self) -> Staged<(&'static str, &'static str)> {
        Err(StageError::Unsupported("a workflow"))
    }

    /// How many times the workflows of a repository ran, once every run a push started, and one
    /// its schedule would have started since, is there.
    async fn runs(&self, _repository: &RepositoryPath) -> Staged<Runs> {
        Err(StageError::Unsupported("a workflow's runs"))
    }

    /// A user, an organization and a bot whose accounts the connector finds.
    async fn accounts(&self) -> Staged<Vec<KnownAccount>> {
        Err(StageError::Unsupported("known accounts"))
    }

    /// A repository the personal source's user collaborates on and doesn't own.
    async fn collaboration(&self) -> Staged<Made> {
        Err(StageError::Unsupported("a collaboration"))
    }

    /// A route the connector builds that the instance announces the end of.
    fn deprecated(&self) -> Staged<Template> {
        Err(StageError::Unsupported("a route whose end is announced"))
    }
}

/// What `ask` answers, asked again while `unseen` takes it for something its forge made and
/// doesn't show yet, for as long as the stage says (KIT-17).
pub async fn shown<T, F: Future<Output = T>>(
    stage: &dyn Stage,
    what: &'static str,
    unseen: impl Fn(&T) -> bool,
    ask: impl Fn() -> F,
) -> T {
    let mut asked = 0;
    loop {
        let answered = ask().await;
        asked += 1;
        if !unseen(&answered) || !stage.shows_late(what, asked).await {
            return answered;
        }
    }
}
