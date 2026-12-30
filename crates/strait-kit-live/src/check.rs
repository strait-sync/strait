// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whether each credential is what the instances file says (KIT-A4): what its probe reports,
//! and that it can't read the repository no credential of the kit's may (KIT-10). A case that
//! needs a role, an expiry or an LFS server fails or is skipped without it, and says so less
//! plainly.

use strait_kit::{Party, StageError, Staged, Subject};
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Namespace, NamespaceKind, Outcome, Probe, ReadCopy, ReplicaKey};

use crate::instances::Instances;

/// Asks the forge with every credential of the subject `name`, and prints a line on each, all at
/// once: other subjects' may be asked meanwhile. Whether all are as the file says. Changes nothing.
pub async fn check(name: &str, instances: &Instances, subject: &Subject) -> bool {
    let mut lines = vec![format!("== {name}: its credentials ==")];
    let described = &instances.subjects[name];
    let namespace = &subject.namespace;
    let mut held = vec![(&described.credential, &subject.main, namespace, true)];
    for (other, party) in described.others.iter().zip(&subject.others) {
        held.push((&other.credential, party, namespace, false));
    }
    let mut hands = vec![(&described.hands, namespace)];
    for (described, personal) in described.personal.iter().zip(&subject.personal) {
        let namespace = &personal.namespace;
        held.push((&described.credential, &personal.party, namespace, true));
        for (other, party) in described.others.iter().zip(&personal.others) {
            held.push((&other.credential, party, namespace, true));
        }
        hands.push((&described.hands, namespace));
    }

    let user = subject.personal.as_ref();
    let user = user.map(|personal| personal.namespace.login.as_str());

    let mut passed = true;
    let mut told = |credential: &str, wrong: &[String]| {
        lines.push(match wrong {
            [] => format!("{credential}: as set up"),
            wrong => format!("{credential}: FAIL: {}", wrong.join(", ")),
        });
        passed &= wrong.is_empty();
    };
    for (credential, party, namespace, owner) in held {
        // An App is of the account it is installed on, and a user's token of the user.
        let app = instances.config.credentials[credential].kind == "github-app";
        let own = app || namespace.kind == NamespaceKind::User;
        let expected = Expected {
            account: own.then_some(&namespace.login),
            not_of: user.filter(|_| !own),
            role: party.role,
            expires: party.expires,
            destination: subject.destination,
            owner: owner && subject.destination,
        };
        let wrong = mismatches(&expected, party, namespace, subject.unreadable.as_ref()).await;
        told(credential, &wrong);
    }
    for (credential, namespace) in hands {
        if let Some(credential) = credential {
            let held = subject.stage.repositories(&namespace.login).await;
            let wrong: Vec<String> = unreached(held).into_iter().collect();
            told(credential, &wrong);
        }
    }
    println!("{}\n", lines.join("\n"));
    passed
}

/// What is wrong with the credential that makes the changes a person would, by the repositories
/// it lists in its namespace, where one is kept for this. What it may change shows only once a
/// case has it do so.
fn unreached(held: Staged<Vec<String>>) -> Option<String> {
    match held {
        Ok(held) if held.is_empty() => Some("it sees no repository in its namespace".into()),
        Ok(_) => None,
        Err(StageError::Failed(_, status)) => Some(format!(
            "its listing of its namespace's repositories ends in {status}"
        )),
        Err(StageError::Unsupported(_)) => Some("nothing lists its repositories".into()),
    }
}

/// What of a credential isn't as expected.
async fn mismatches(
    expected: &Expected<'_>,
    party: &Party,
    namespace: &Namespace,
    unreadable: Option<&ReplicaKey>,
) -> Vec<String> {
    let mut wrong: Vec<String> = match party.connector.probe(namespace).await {
        Ok(probe) => misreported(expected, &probe)
            .into_iter()
            .map(str::to_string)
            .collect(),
        // Its name is from a closed list: what the forge answered stays out of it.
        Err(outcome) => vec![format!("its probe ends in {}", outcome.name())],
    };
    if let Some(unreadable) = unreadable {
        let read = ReadCopy {
            replica: unreadable.clone(),
            parent: None,
            kind: ObjectKind::Repository,
            copy: None,
        };
        match party.connector.read_copy(read).await {
            Err(Outcome::NoAccess | Outcome::NotFound) => {}
            Err(outcome) => wrong.push(format!(
                "its read of the unreadable repository ends in {}",
                outcome.name()
            )),
            Ok(_) => wrong.push("it reads the unreadable repository".to_string()),
        }
    }
    wrong
}

/// What a credential was set up as.
struct Expected<'a> {
    /// The login of its account, where it is the namespace's own.
    account: Option<&'a str>,
    /// The login of an account it isn't of.
    not_of: Option<&'a str>,
    role: Option<&'static str>,
    expires: bool,
    /// Whether it is a destination's, and whether its account owns the namespace there.
    destination: bool,
    owner: bool,
}

/// What a probe reports otherwise than expected, in the kit's own words: they land in public
/// logs (KIT-5).
fn misreported(expected: &Expected<'_>, probe: &Probe) -> Vec<&'static str> {
    let role = probe.role.as_ref().and_then(|role| role.held.as_deref());
    let of = |login: &str| probe.account.login.eq_ignore_ascii_case(login);
    [
        (probe.namespace.is_none(), "its namespace isn't found"),
        (
            expected.account.is_some_and(|login| !of(login)),
            "it is of another account",
        ),
        (
            expected.not_of.is_some_and(of),
            "it is of the kit's user, whose own namespace it would pass for",
        ),
        (
            expected.role.is_some() && role != expected.role,
            "it has another role",
        ),
        (
            expected.owner && probe.namespace_owner != Some(true),
            "it doesn't own the namespace",
        ),
        (
            probe.expires_at.is_some() != expected.expires,
            "its expiry isn't the one of the file",
        ),
        (
            expected.destination && probe.lfs != Some(true),
            "the instance has no LFS server",
        ),
    ]
    .into_iter()
    .filter_map(|(wrong, what)| wrong.then_some(what))
    .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// A probe of a destination's namespace, with these fields changed.
    fn probe(changed: Value) -> Probe {
        let mut probe = json!({
            "account": { "id": 7, "login": "kit-bot" },
            "namespace": { "kind": "organization", "id": 5, "login": "kit" },
            "namespace_owner": true,
            "can_create": true,
            "lfs": true,
            "role": { "held": "Owner", "needed": "Maintainer" },
            "expires_at": "2027-01-01T00:00:00Z",
        });
        let changed = changed.as_object().unwrap().clone();
        probe.as_object_mut().unwrap().extend(changed);
        serde_json::from_value(probe).unwrap()
    }

    const OWNER: Expected = Expected {
        account: None,
        not_of: None,
        role: Some("Owner"),
        expires: true,
        destination: true,
        owner: true,
    };

    #[test]
    fn a_credential_as_set_up_has_nothing_said_of_it() {
        assert_eq!(misreported(&OWNER, &probe(json!({}))), [""; 0]);
    }

    #[test]
    fn a_lesser_role_than_the_file_s_is_told() {
        let lesser = json!({
            "role": { "held": "Maintainer", "needed": "Maintainer" },
            "namespace_owner": false,
        });
        let told = ["it has another role", "it doesn't own the namespace"];
        assert_eq!(misreported(&OWNER, &probe(lesser.clone())), told);
        let maintainer = Expected {
            role: Some("Maintainer"),
            owner: false,
            ..OWNER
        };
        assert_eq!(misreported(&maintainer, &probe(lesser)), [""; 0]);
    }

    #[test]
    fn an_expiry_is_told_where_the_file_has_none_and_the_other_way_about() {
        let told = ["its expiry isn't the one of the file"];
        assert_eq!(
            misreported(&OWNER, &probe(json!({ "expires_at": null }))),
            told
        );
        let lasting = Expected {
            expires: false,
            ..OWNER
        };
        assert_eq!(misreported(&lasting, &probe(json!({}))), told);
    }

    #[test]
    fn a_namespace_nobody_finds_is_told() {
        let told = ["its namespace isn't found"];
        assert_eq!(
            misreported(&OWNER, &probe(json!({ "namespace": null }))),
            told
        );
    }

    /// As where the App's two installations, or two tokens, are taken for each other.
    #[test]
    fn a_credential_of_another_account_is_told() {
        let of = |account| Expected {
            account: Some(account),
            ..OWNER
        };
        let told = ["it is of another account"];
        assert_eq!(misreported(&of("kit"), &probe(json!({}))), told);
        // Logins are compared as forges do.
        assert_eq!(misreported(&of("Kit-Bot"), &probe(json!({}))), [""; 0]);
    }

    /// The user's own token passes for theirs whatever it was made for (ADR 0017), so the
    /// organization's is another account's, or KIT-C24 and KIT-C25 fail.
    #[test]
    fn an_organization_s_credential_of_the_kit_s_user_is_told() {
        let not_of = |user| Expected {
            not_of: Some(user),
            ..OWNER
        };
        let told = ["it is of the kit's user, whose own namespace it would pass for"];
        assert_eq!(misreported(&not_of("Kit-Bot"), &probe(json!({}))), told);
        assert_eq!(misreported(&not_of("kit-user"), &probe(json!({}))), [""; 0]);
    }

    #[test]
    fn the_hands_are_told_that_dont_answer_or_reach_nothing() {
        assert_eq!(unreached(Ok(vec!["keep".into()])), None);
        assert_eq!(
            unreached(Ok(Vec::new())).unwrap(),
            "it sees no repository in its namespace"
        );
        let refused = Err(StageError::Failed("a namespace's repositories", 401));
        assert_eq!(
            unreached(refused).unwrap(),
            "its listing of its namespace's repositories ends in 401"
        );
    }

    /// KIT-9: only a destination has replicas to push LFS objects to.
    #[test]
    fn a_destination_without_an_lfs_server_is_told() {
        let off = probe(json!({ "lfs": false }));
        assert_eq!(
            misreported(&OWNER, &off),
            ["the instance has no LFS server"]
        );
        let source = Expected {
            role: None,
            destination: false,
            owner: false,
            ..OWNER
        };
        let read = json!({ "lfs": null, "namespace_owner": null, "role": null });
        assert_eq!(misreported(&source, &probe(read)), [""; 0]);
    }
}
