//! Makes the F5 key of the built-in keyboard, which is the Dictation key unless `Fn` is held,
//! type F18 instead, so that a global shortcut can use it. `Fn`+F5 stays F5.
//!
//! macOS keeps one list of changed keys per keyboard. Others in the list are not ours: they are
//! written back as they were, and nothing is written if the list cannot be understood.

use std::process::{Command, Output};

use anyhow::{Context as _, Result, bail, ensure};

/// HID usages: the page in the upper 32 bits, the key in the lower ones.
const DICTATION: u64 = 0xC_0000_00CF;
const F18: u64 = 0x7_0000_006D;

const BUILT_IN_KEYBOARD: &str =
    r#"{"Product":"Apple Internal Keyboard / Trackpad","PrimaryUsagePage":1,"PrimaryUsage":6}"#;
const PROPERTY: &str = "UserKeyMapping";
const FROM: &str = "HIDKeyboardModifierMappingSrc";
const TO: &str = "HIDKeyboardModifierMappingDst";

#[derive(Clone, Copy, Debug, PartialEq)]
struct Change {
    from: u64,
    to: u64,
}

const OURS: Change = Change {
    from: DICTATION,
    to: F18,
};

/// Lasts until [`restore`] or a restart of the Mac.
pub fn remap() -> Result<()> {
    let changes = read()?;
    match with_ours(&changes)? {
        Some(changes) => write(&changes),
        None => Ok(()),
    }
}

pub fn restore() -> Result<()> {
    let changes = read()?;
    match without_ours(&changes) {
        Some(changes) => write(&changes),
        None => Ok(()),
    }
}

/// `None` if there is nothing to write.
fn with_ours(changes: &[Change]) -> Result<Option<Vec<Change>>> {
    match changes.iter().find(|change| change.from == DICTATION) {
        // Left behind by a crash.
        Some(change) if *change == OURS => Ok(None),
        Some(_) => bail!("another app already changed what it does"),
        None => Ok(Some([changes, &[OURS]].concat())),
    }
}

/// `None` if there is nothing to write.
fn without_ours(changes: &[Change]) -> Option<Vec<Change>> {
    changes.contains(&OURS).then(|| {
        let others = changes.iter().filter(|change| **change != OURS);
        others.copied().collect()
    })
}

fn read() -> Result<Vec<Change>> {
    let output = hidutil(&["--get", PROPERTY])?;
    parse(&String::from_utf8(output.stdout)?)
}

fn write(changes: &[Change]) -> Result<()> {
    hidutil(&["--set", &to_json(changes)]).map(drop)
}

fn hidutil(args: &[&str]) -> Result<Output> {
    let output = Command::new("/usr/bin/hidutil")
        .args(["property", "--matching", BUILT_IN_KEYBOARD])
        .args(args)
        .output()
        .context("cannot run hidutil")?;
    ensure!(
        output.status.success(),
        "hidutil failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output)
}

fn to_json(changes: &[Change]) -> String {
    let changes: Vec<_> = changes
        .iter()
        .map(|change| serde_json::json!({ FROM: change.from, TO: change.to }))
        .collect();
    serde_json::json!({ PROPERTY: changes }).to_string()
}

/// Reads the table `hidutil` prints: a header, then for each keyboard a line with its id, the
/// property and either `(null)` or a list that goes on over the next lines.
fn parse(table: &str) -> Result<Vec<Change>> {
    let mut keyboards: Vec<Vec<Change>> = Vec::new();
    let (mut from, mut to) = (None, None);
    for line in table.lines().skip(1).map(str::trim) {
        if let Some((_, value)) = line.split_once(PROPERTY) {
            ensure!(
                matches!(value.trim(), "(null)" | "("),
                "cannot read the changed keys: {line}"
            );
            keyboards.push(Vec::new());
        } else if let Some((name, value)) = line.split_once('=') {
            let value = value.trim().trim_end_matches(';').parse();
            let value = value.with_context(|| format!("cannot read the changed keys: {line}"))?;
            match name.trim() {
                FROM => from = Some(value),
                TO => to = Some(value),
                _ => bail!("cannot read the changed keys: {line}"),
            }
        } else if line.starts_with('}') {
            let (Some(from), Some(to), Some(changes)) =
                (from.take(), to.take(), keyboards.last_mut())
            else {
                bail!("cannot read the changed keys: one is incomplete");
            };
            changes.push(Change { from, to });
        } else {
            ensure!(
                matches!(line, "" | "{" | ")"),
                "cannot read the changed keys: {line}"
            );
        }
    }
    let first = keyboards.pop().context("there is no built-in keyboard")?;
    ensure!(
        keyboards.iter().all(|changes| *changes == first),
        "the changed keys differ between keyboards"
    );
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "RegistryID  Key                   Value\n";
    const CAPS_TO_ESCAPE: Change = Change {
        from: 0x7_0000_0039,
        to: 0x7_0000_0029,
    };

    /// As printed by `hidutil`.
    fn table(keyboards: &[&[Change]]) -> String {
        let mut table = HEADER.to_owned();
        for changes in keyboards {
            table += "100000caf   UserKeyMapping   (\n";
            let blocks: Vec<_> = changes
                .iter()
                .map(|Change { from, to }| {
                    format!("        {{\n        {TO} = {to};\n        {FROM} = {from};\n    }}")
                })
                .collect();
            table += &blocks.join(",\n");
            table += if blocks.is_empty() { ")\n" } else { "\n)\n" };
        }
        table
    }

    #[test]
    fn reads_what_hidutil_prints() {
        let null = format!("{HEADER}100000caf   UserKeyMapping   (null)\n");
        let one = format!(
            "{HEADER}100000caf   UserKeyMapping   (\n        {{\n        \
             HIDKeyboardModifierMappingDst = 30064771181;\n        \
             HIDKeyboardModifierMappingSrc = 51539607759;\n    }}\n)\n"
        );
        for (text, expected) in [
            (null, vec![]),
            (table(&[&[]]), vec![]),
            (one, vec![OURS]),
            (
                table(&[&[CAPS_TO_ESCAPE, OURS]]),
                vec![CAPS_TO_ESCAPE, OURS],
            ),
            (table(&[&[OURS], &[OURS]]), vec![OURS]),
        ] {
            assert_eq!(parse(&text).unwrap(), expected, "{text}");
        }
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        for text in [
            String::new(),
            HEADER.to_owned(),
            table(&[&[OURS], &[]]),
            format!("{HEADER}100000caf   UserKeyMapping   [1]\n"),
            table(&[&[OURS]]).replace("51539607759", "Dictation"),
            table(&[&[OURS]]).replace(FROM, "Other"),
            table(&[&[OURS]]).replace(&format!("{FROM} = 51539607759;"), ""),
        ] {
            assert!(parse(&text).is_err(), "{text}");
        }
    }

    #[test]
    fn keeps_the_other_changed_keys() {
        let changed = with_ours(&[CAPS_TO_ESCAPE]).unwrap().unwrap();
        assert_eq!(changed, [CAPS_TO_ESCAPE, OURS]);
        assert_eq!(without_ours(&changed).unwrap(), [CAPS_TO_ESCAPE]);
    }

    #[test]
    fn writes_nothing_when_there_is_nothing_to_change() {
        assert_eq!(with_ours(&[OURS]).unwrap(), None);
        assert_eq!(without_ours(&[CAPS_TO_ESCAPE]), None);
    }

    #[test]
    fn leaves_a_dictation_key_changed_by_someone_else() {
        let theirs = Change {
            to: CAPS_TO_ESCAPE.to,
            ..OURS
        };
        assert!(with_ours(&[theirs]).is_err());
        assert_eq!(without_ours(&[theirs]), None);
    }

    #[test]
    fn writes_json() {
        let json: serde_json::Value = serde_json::from_str(&to_json(&[OURS])).unwrap();
        assert_eq!(json[PROPERTY][0][FROM], 0xC_0000_00CF_u64);
        assert_eq!(json[PROPERTY][0][TO], 0x7_0000_006D_u64);
        assert_eq!(to_json(&[]), r#"{"UserKeyMapping":[]}"#);
    }
}
