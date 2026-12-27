# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

"""Extract from GitLab's OpenAPI description what checks the connector's types (GL-1, GL-2).

Usage: python3 -I scripts/gitlab-spec/extract.py <openapi_v3.yaml> <commit>

The description is CC BY-SA 4.0. Only names, types, paths and enumerated values go into the
output, never a description, a summary or an example (ADR 0001): each value written here is
picked by its key, so prose can't follow it. The output is
`crates/strait-gitlab/tests/fixtures/openapi.json`; the NOTICE names the same commit, which
a test of the crate checks.
"""

import json
import sys
from pathlib import Path

import yaml

PREFIX = "/api/v4"
OUTPUT = (
    Path(__file__).resolve().parents[2]
    / "crates/strait-gitlab/tests/fixtures/openapi.json"
)

# Every endpoint the connector requests, the crate's and its own.
ENDPOINTS = [
    "GET /user",
    "GET /metadata",
    "GET /personal_access_tokens/self",
    "POST /markdown",
    "GET /namespaces/{id}",
    "GET /groups/{id}",
    "GET /groups/{id}/members/all",
    "GET /groups/{id}/projects",
    "GET /groups/{id}/issues",
    "GET /groups/{id}/releases",
    "GET /users/{id}/events",
    "POST /projects",
    "GET /projects/{id}",
    "PUT /projects/{id}",
    "DELETE /projects/{id}",
    "POST /projects/{id}/archive",
    "POST /projects/{id}/unarchive",
    "GET /projects/{id}/protected_branches/{name}",
    "POST /projects/{id}/protected_branches",
    "PATCH /projects/{id}/protected_branches/{name}",
    "DELETE /projects/{id}/protected_branches/{name}",
    "PUT /projects/{id}/integrations/custom-issue-tracker",
    "GET /projects/{id}/repository/commits/{sha}",
    "GET /projects/{id}/issues",
    "POST /projects/{id}/issues",
    "PUT /projects/{id}/issues/{issue_iid}",
    "GET /projects/{id}/issues/{noteable_id}/notes",
    "POST /projects/{id}/issues/{noteable_id}/notes",
    "GET /projects/{id}/issues/{noteable_id}/notes/{note_id}",
    "PUT /projects/{id}/issues/{noteable_id}/notes/{note_id}",
    "DELETE /projects/{id}/issues/{noteable_id}/notes/{note_id}",
    "GET /projects/{id}/merge_requests",
    "GET /projects/{id}/(-/)search",
    "GET /projects/{id}/labels",
    "POST /projects/{id}/labels",
    "GET /projects/{id}/labels/{name}",
    "PUT /projects/{id}/labels/{name}",
    "DELETE /projects/{id}/labels/{name}",
    "GET /projects/{id}/milestones",
    "POST /projects/{id}/milestones",
    "GET /projects/{id}/milestones/{milestone_id}",
    "PUT /projects/{id}/milestones/{milestone_id}",
    "DELETE /projects/{id}/milestones/{milestone_id}",
    "GET /projects/{id}/releases",
    "POST /projects/{id}/releases",
    "GET /projects/{id}/releases/{tag_name}",
    "PUT /projects/{id}/releases/{tag_name}",
    "DELETE /projects/{id}/releases/{tag_name}",
    "GET /projects/{id}/releases/{tag_name}/assets/links",
    "POST /projects/{id}/releases/{tag_name}/assets/links",
    "GET /projects/{id}/releases/{tag_name}/assets/links/{link_id}",
    "PUT /projects/{id}/releases/{tag_name}/assets/links/{link_id}",
    "DELETE /projects/{id}/releases/{tag_name}/assets/links/{link_id}",
    "GET /projects/{id}/uploads",
    "POST /projects/{id}/uploads",
    "DELETE /projects/{id}/uploads/{upload_id}",
]


def main(source, commit):
    with open(source, encoding="utf-8") as file:
        spec = yaml.load(file, Loader=yaml.CSafeLoader)
    schemas = spec["components"]["schemas"]
    wanted = {}

    def named(schema):
        """A schema's type: a scalar, a list of one, or the name of an object's schema."""
        if "$ref" in schema:
            name = schema["$ref"].rsplit("/", 1)[1]
            if name not in wanted:
                wanted[name] = None
                wanted[name] = fields(schemas[name])
            return name
        if schema.get("type") == "array":
            return [named(schema.get("items", {}))]
        if schema.get("type") == "object" and "properties" in schema:
            return fields(schema)
        if "enum" in schema:
            return {"enum": [value for value in schema["enum"] if value is not None]}
        return schema.get("type", "any")

    def fields(schema):
        return {
            name: named(value)
            for name, value in sorted(schema.get("properties", {}).items())
        }

    endpoints = {}
    for endpoint in ENDPOINTS:
        method, path = endpoint.split(" ")
        operation = spec["paths"][PREFIX + path][method.lower()]
        entry = {
            "query": sorted(
                parameter["name"]
                for parameter in operation.get("parameters", [])
                if parameter["in"] == "query"
            ),
        }
        for content in operation.get("requestBody", {}).get("content", {}).values():
            entry["body"] = named(content["schema"])
        for status, response in operation["responses"].items():
            if status.startswith("2"):
                entry["status"] = int(status)
                for content in response.get("content", {}).values():
                    entry["response"] = named(content["schema"])
        endpoints[endpoint] = entry
    result = {
        "commit": commit,
        "endpoints": endpoints,
        "schemas": {name: wanted[name] for name in sorted(wanted)},
    }
    OUTPUT.write_text(json.dumps(result, indent=1, sort_keys=True) + "\n", encoding="utf-8")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2])
