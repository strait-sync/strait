// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The LFS allowance: the bytes of LFS objects Strait downloaded from each source
//! namespace in each billing month, counted before each download, which a restart keeps
//! (GIT-22).

use super::Result;

/// A source namespace and a billing month, as the allowance counts them: the namespace's
/// instance and login, and the month, `YYYY-MM`, in UTC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LfsMonth<'a> {
    pub(crate) instance: &'a str,
    pub(crate) namespace: &'a str,
    pub(crate) month: &'a str,
}

pub(crate) trait LfsStore {
    /// The bytes counted against the allowance of `month`.
    fn lfs_spent(&self, month: &LfsMonth<'_>) -> Result<u64>;
    /// Counts `bytes` against the allowance of `month`, before they are downloaded.
    fn charge_lfs(&mut self, month: &LfsMonth<'_>, bytes: u64) -> Result<()>;
    /// Gives back `bytes` counted for objects that didn't come: the source couldn't serve
    /// them.
    fn refund_lfs(&mut self, month: &LfsMonth<'_>, bytes: u64) -> Result<()>;
}
