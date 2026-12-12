// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Reading values as the schema means them (PROTO-9).

use serde::{Deserialize, Deserializer};

/// Reads a nullable list: `null` is empty, as absent is. The generated code deserializes
/// every optional list with it; nothing writes `null`, since an empty list is written as
/// absent.
pub(crate) fn null_as_empty<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}
