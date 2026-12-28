// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The account behind each credential, and Strait's own accounts on each instance (ST-17).

use strait_sdk::protocol::Account;

use super::Result;

pub(crate) trait AccountStore {
    /// The account a credential resolved to at first use, or the one accepted since, as
    /// budgets name it: `user:<id>` or `installation:<id>`. None for one not used yet.
    fn credential_account(&self, instance: &str, credential: &str) -> Result<Option<String>>;

    /// Records the account a credential resolves to, in place of the one it had.
    fn record_credential_account(
        &mut self,
        instance: &str,
        credential: &str,
        account: &str,
    ) -> Result<()>;

    /// Records that Strait writes as `account` on an instance, under the login it has now.
    fn record_written_as(&mut self, instance: &str, account: &Account) -> Result<()>;

    /// Every account Strait has written as on an instance, by id.
    fn written_as(&self, instance: &str) -> Result<Vec<Account>>;
}
