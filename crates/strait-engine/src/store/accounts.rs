// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The account behind each credential, and Strait's own accounts on each instance (ST-17).

use jiff::Timestamp;
use strait_sdk::protocol;

use super::Result;
use crate::pacing::budget::Account;

/// The account recorded for a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Recorded {
    /// The one it resolved to at first use, or the one accepted since.
    pub(crate) account: Account,
    /// Another one that the last probe found, which waits for `credential accept`.
    pub(crate) found: Option<Account>,
}

pub(crate) trait AccountStore {
    /// The account recorded for a credential, none for one not used yet.
    fn credential_account(&self, instance: &str, credential: &str) -> Result<Option<Recorded>>;

    /// Records the account a credential resolves to, in place of the one it had. Nothing
    /// waits to be accepted any more.
    fn record_credential_account(
        &mut self,
        instance: &str,
        credential: &str,
        account: Account,
    ) -> Result<()>;

    /// Records that a probe found another account behind a credential than the one it has,
    /// at `at` unless it was found already: when its condition began (ADR 0016).
    fn record_found_account(
        &mut self,
        instance: &str,
        credential: &str,
        found: Account,
        at: Timestamp,
    ) -> Result<()>;

    /// Records that Strait writes as `account` on an instance, under the login it has now.
    fn record_written_as(&mut self, instance: &str, account: &protocol::Account) -> Result<()>;

    /// Every account Strait has written as on an instance, by id.
    fn written_as(&self, instance: &str) -> Result<Vec<protocol::Account>>;
}
