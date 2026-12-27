use anyhow::{Result, bail};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

fn sections(labels: Option<&[String]>) -> Map<String, Value> {
    labels
        .into_iter()
        .flatten()
        .map(|label| {
            let slug = label
                .to_lowercase()
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("_");
            (
                slug,
                json!({"type":"string","minLength":1,"description":label}),
            )
        })
        .collect()
}

pub fn review(labels: Option<&[String]>) -> Value {
    let sections = sections(labels);
    json!({
        "type":"object", "additionalProperties":false, "required":["comments"],
        "properties":{"comments":{
            "type":"array","description":"Every verified finding in a single exhaustive pass; no weak maybes, no praise, no restating the diff.",
            "items":{"type":"object","additionalProperties":false,
                "required":["id","file","line","severity","kind","title","sections","suggestion"],
                "properties":{
                    "id":{"type":["string","null"],"description":"Existing 8-character hex ID or null for a new finding."},
                    "file":{"type":["string","null"],"description":"Repo-relative path; null for a general comment."},
                    "line":{"type":["integer","null"],"description":"New-side line number; null for a general comment."},
                    "severity":{"type":"string","enum":["info","minor","major","critical"]},
                    "kind":{"type":"string","description":"e.g. bug, simplify, security, product, docs, test, decision."},
                    "title":{"type":"string","minLength":1,"description":"Short issue title (at most ~60 chars, no trailing period)."},
                    "sections":{"type":"object","additionalProperties":false,"required":sections.keys().collect::<Vec<_>>(),"properties":sections,
                        "description":"One short sentence per section; inline markdown is fine."},
                    "suggestion":{"type":["string","null"],"description":"Concrete fix or simplification, or null when none."}
                }
            }
        }}
    })
}

pub fn validate(output: Value, labels: Option<&[String]>) -> Result<Vec<Value>> {
    let Value::Array(comments) = output["comments"].clone() else {
        bail!("Missing comments");
    };
    let section_keys = sections(labels);
    let mut ids = HashSet::new();
    let nonempty = |value: &Value| value.as_str().is_some_and(|s| !s.trim().is_empty());
    let nullable_string =
        |value: Option<&Value>| value.is_some_and(|v| v.is_null() || v.is_string());
    for c in &comments {
        let sections_ok = c["sections"].as_object().is_some_and(|actual| {
            actual.len() == section_keys.len()
                && section_keys
                    .keys()
                    .all(|key| actual.get(key).is_some_and(nonempty))
        });
        let id_ok = c
            .get("id")
            .is_some_and(|v| v.is_null() || (nonempty(v) && ids.insert(v)));
        if !id_ok
            || !nonempty(&c["title"])
            || !c["kind"].is_string()
            || !matches!(
                c["severity"].as_str(),
                Some("critical" | "major" | "minor" | "info")
            )
            || !nullable_string(c.get("file"))
            || !nullable_string(c.get("suggestion"))
            || !c.get("line").is_some_and(|v| {
                v.is_null() || v.as_f64().is_some_and(|n| n > 0.0 && n.fract() == 0.0)
            })
            || !sections_ok
        {
            bail!("Invalid finding {}", c["id"]);
        }
    }
    Ok(comments)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_comment() -> Value {
        json!({
            "id": "abcdef12",
            "file": "src/lib.rs",
            "line": 1,
            "severity": "major",
            "kind": "bug",
            "title": "Null pointer dereference",
            "sections": {
                "problem": "Dereferences unchecked value",
                "when": "When input is empty",
                "impact": "Process panics"
            },
            "suggestion": "Return an error instead"
        })
    }

    fn default_labels() -> Vec<String> {
        vec!["Problem".into(), "When".into(), "Impact".into()]
    }

    #[test]
    fn review_schema_slugifies_labels_and_handles_none() {
        let labels = vec!["First Change".into(), "When / Impact".into()];
        let schema = review(Some(&labels));
        let sections = &schema["properties"]["comments"]["items"]["properties"]["sections"];
        assert_eq!(sections["required"], json!(["first_change", "when_impact"]));
        assert_eq!(
            sections["properties"]["first_change"]["description"],
            "First Change"
        );
        assert_eq!(
            sections["properties"]["when_impact"]["description"],
            "When / Impact"
        );

        let empty = review(None);
        let empty_sections = &empty["properties"]["comments"]["items"]["properties"]["sections"];
        assert_eq!(empty_sections["required"], json!([]));
        assert_eq!(empty_sections["properties"], json!({}));
    }

    #[test]
    fn validate_rejects_missing_or_non_array_comments() {
        for output in [
            json!({}),
            json!({"comments": null}),
            json!({"comments": "none"}),
            json!({"comments": {}}),
        ] {
            let err = validate(output, Some(&default_labels())).unwrap_err();
            assert_eq!(err.to_string(), "Missing comments");
        }
    }

    #[test]
    fn validate_accepts_empty_comments_and_multiple_null_ids() {
        let labels = default_labels();
        assert_eq!(
            validate(json!({"comments": []}), Some(&labels)).unwrap(),
            Vec::<Value>::new()
        );

        let mut first = valid_comment();
        first["id"] = Value::Null;
        let mut second = valid_comment();
        second["id"] = Value::Null;
        let out = validate(json!({"comments": [first, second]}), Some(&labels)).unwrap();
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn validate_rejects_invalid_and_duplicate_ids() {
        let labels = default_labels();
        for bad_id in [json!(""), json!("   "), json!(42), json!(true)] {
            let mut comment = valid_comment();
            comment["id"] = bad_id.clone();
            let err = validate(json!({"comments": [comment]}), Some(&labels)).unwrap_err();
            assert_eq!(err.to_string(), format!("Invalid finding {bad_id}"));
        }

        let mut missing_id = valid_comment();
        missing_id.as_object_mut().unwrap().remove("id");
        let err = validate(json!({"comments": [missing_id]}), Some(&labels)).unwrap_err();
        assert_eq!(err.to_string(), "Invalid finding null");

        let dup = valid_comment();
        let err = validate(json!({"comments": [dup.clone(), dup]}), Some(&labels)).unwrap_err();
        assert_eq!(err.to_string(), "Invalid finding \"abcdef12\"");
    }

    #[test]
    fn validate_checks_line_boundaries() {
        let labels = default_labels();
        for ok_line in [Value::Null, json!(1), json!(42)] {
            let mut comment = valid_comment();
            comment["line"] = ok_line;
            assert!(validate(json!({"comments": [comment]}), Some(&labels)).is_ok());
        }
        for bad_line in [json!(0), json!(-1), json!(1.5), json!("1")] {
            let mut comment = valid_comment();
            comment["line"] = bad_line;
            let err = validate(json!({"comments": [comment]}), Some(&labels)).unwrap_err();
            assert_eq!(err.to_string(), "Invalid finding \"abcdef12\"");
        }
    }

    #[test]
    fn validate_checks_severity_values() {
        let labels = default_labels();
        for ok_sev in ["critical", "major", "minor", "info"] {
            let mut comment = valid_comment();
            comment["severity"] = json!(ok_sev);
            assert!(validate(json!({"comments": [comment]}), Some(&labels)).is_ok());
        }
        for bad_sev in [json!("high"), json!(""), json!(null), json!(1)] {
            let mut comment = valid_comment();
            comment["severity"] = bad_sev;
            let err = validate(json!({"comments": [comment]}), Some(&labels)).unwrap_err();
            assert_eq!(err.to_string(), "Invalid finding \"abcdef12\"");
        }
    }

    #[test]
    fn validate_checks_title_kind_file_and_suggestion() {
        let labels = default_labels();
        for (field, bad_value) in [
            ("title", json!("")),
            ("title", json!("   ")),
            ("title", Value::Null),
            ("kind", Value::Null),
            ("kind", json!(123)),
            ("file", json!(123)),
            ("suggestion", json!(false)),
        ] {
            let mut comment = valid_comment();
            comment[field] = bad_value;
            let err = validate(json!({"comments": [comment]}), Some(&labels)).unwrap_err();
            assert_eq!(err.to_string(), "Invalid finding \"abcdef12\"");
        }

        for missing_field in ["kind", "file", "suggestion"] {
            let mut comment = valid_comment();
            comment.as_object_mut().unwrap().remove(missing_field);
            let err = validate(json!({"comments": [comment]}), Some(&labels)).unwrap_err();
            assert_eq!(err.to_string(), "Invalid finding \"abcdef12\"");
        }

        let mut nullable_ok = valid_comment();
        nullable_ok["file"] = Value::Null;
        nullable_ok["suggestion"] = Value::Null;
        assert!(validate(json!({"comments": [nullable_ok]}), Some(&labels)).is_ok());
    }

    #[test]
    fn validate_checks_sections_for_labeled_and_unlabeled_reviews() {
        let labels = default_labels();
        // Missing section key
        let mut missing = valid_comment();
        missing["sections"]
            .as_object_mut()
            .unwrap()
            .remove("impact");
        assert_eq!(
            validate(json!({"comments": [missing]}), Some(&labels))
                .unwrap_err()
                .to_string(),
            "Invalid finding \"abcdef12\""
        );
        // Extra section key
        let mut extra = valid_comment();
        extra["sections"]["extra"] = json!("Extra");
        assert_eq!(
            validate(json!({"comments": [extra]}), Some(&labels))
                .unwrap_err()
                .to_string(),
            "Invalid finding \"abcdef12\""
        );
        // Blank section value
        let mut blank = valid_comment();
        blank["sections"]["problem"] = json!("  \t ");
        assert_eq!(
            validate(json!({"comments": [blank]}), Some(&labels))
                .unwrap_err()
                .to_string(),
            "Invalid finding \"abcdef12\""
        );
        // Non-object sections
        let mut non_obj = valid_comment();
        non_obj["sections"] = json!([]);
        assert_eq!(
            validate(json!({"comments": [non_obj]}), Some(&labels))
                .unwrap_err()
                .to_string(),
            "Invalid finding \"abcdef12\""
        );
        // labels: None accepts empty sections object, rejects extra keys
        let mut none_ok = valid_comment();
        none_ok["sections"] = json!({});
        assert!(validate(json!({"comments": [none_ok]}), None).is_ok());

        let mut none_extra = valid_comment();
        none_extra["sections"] = json!({"problem": "Not allowed"});
        assert_eq!(
            validate(json!({"comments": [none_extra]}), None)
                .unwrap_err()
                .to_string(),
            "Invalid finding \"abcdef12\""
        );
    }
}
