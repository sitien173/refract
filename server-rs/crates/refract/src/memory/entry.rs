//! One entry of a memory file. A file is a header and a list of sections, and each section starts at a line that
//! starts with `## `. The functions work on bytes, so that a rewrite keeps every other section as it is.

use sha2::{Digest, Sha256};

use super::{Confidence, Entry, Kind, Status, Tier};

const KEYS: [&str; 8] = [
    "Kind",
    "Status",
    "Date",
    "Confidence",
    "Source",
    "Supersedes",
    "Superseded by",
    "Pinned",
];

/// An entry with the lines that only the file holds.
pub(crate) struct Record {
    pub(crate) entry: Entry,
    pub(crate) source: Option<String>,
    pub(crate) supersedes: Option<String>,
}

/// True for `M-` and 4 lowercase hex characters.
pub(crate) fn is_id(text: &str) -> bool {
    text.strip_prefix("M-").is_some_and(|hex| {
        hex.len() == 4 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// The header of a file and its sections. Together they are the whole file.
pub(crate) fn split(file: &[u8]) -> (&[u8], Vec<&[u8]>) {
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in file.split_inclusive(|byte| *byte == b'\n') {
        // A byte order mark stays in the header.
        let mark = if offset == 0 && line.starts_with(BOM) {
            BOM.len()
        } else {
            0
        };
        if line[mark..].starts_with(b"## ") {
            starts.push(offset + mark);
        }
        offset += line.len();
    }
    let header = &file[..starts.first().copied().unwrap_or(file.len())];
    let ends = starts.iter().skip(1).copied().chain([file.len()]);
    let sections = starts
        .iter()
        .zip(ends)
        .map(|(&start, end)| &file[start..end]);
    (header, sections.collect())
}

/// The heading of a section for a warning, with no control character.
pub(crate) fn heading(section: &[u8]) -> String {
    let line = section
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let line = String::from_utf8_lossy(line);
    let text: String = line.chars().filter(|c| !c.is_control()).collect();
    text.strip_prefix("## ").unwrap_or(&text).trim().to_owned()
}

const BOM: &[u8] = b"\xef\xbb\xbf";

/// The field of a line, with its key in the spelling of `KEYS`.
fn metadata(line: &str) -> Option<(&'static str, &str)> {
    let (key, value) = line.strip_prefix("- ")?.split_once(':')?;
    let key = KEYS.iter().find(|known| known.eq_ignore_ascii_case(key))?;
    Some((key, value.trim()))
}

/// True for a field that keeps an entry out of the summary. Below the metadata block it would not count, so a
/// section or a reason that has one is refused.
pub(crate) fn hides(line: &str) -> bool {
    metadata(line).is_some_and(|(key, value)| match key {
        "Confidence" => value.eq_ignore_ascii_case(Confidence::Inferred.as_str()),
        "Status" => value.eq_ignore_ascii_case(Status::Superseded.as_str()),
        _ => false,
    })
}

fn choice<T: Copy>(all: &[T], name: fn(T) -> &'static str, value: &str) -> Option<T> {
    all.iter()
        .copied()
        .find(|item| name(*item).eq_ignore_ascii_case(value))
}

/// Read one section. None for a section that this module cannot read. A hand-written heading with no ID is a
/// stated entry, and its ID comes from its title.
pub(crate) fn parse(section: &[u8], tier: Tier, file_status: Status) -> Option<Record> {
    let text = std::str::from_utf8(section).ok()?;
    let mut lines = text.lines();
    let heading = lines.next()?.strip_prefix("## ")?.trim();
    let (id, title) = match heading.split_once(": ") {
        Some((id, title)) if is_id(id) => (id.to_owned(), title.trim()),
        _ => (derived_id(heading), heading),
    };
    if title.is_empty() {
        return None;
    }
    let mut record = Record {
        entry: Entry {
            tier,
            id,
            kind: Kind::Preference,
            status: file_status,
            date: String::new(),
            confidence: Confidence::Stated,
            title: title.to_owned(),
            reason: String::new(),
            pinned: false,
        },
        source: None,
        supersedes: None,
    };
    let mut lines = lines.skip_while(|line| line.trim().is_empty()).peekable();
    while let Some((key, value)) = lines.peek().and_then(|line| metadata(line)) {
        let entry = &mut record.entry;
        match key {
            "Kind" => entry.kind = choice(&Kind::ALL, Kind::as_str, value)?,
            "Status" => entry.status = choice(&Status::ALL, Status::as_str, value)?,
            "Date" => entry.date = value.to_owned(),
            "Confidence" => {
                entry.confidence = choice(&Confidence::ALL, Confidence::as_str, value)?;
            }
            "Pinned" => entry.pinned = value.eq_ignore_ascii_case("yes"),
            "Source" => record.source = Some(value.to_owned()),
            "Supersedes" => record.supersedes = Some(value.to_owned()),
            _ => {}
        }
        lines.next();
    }
    let body: Vec<_> = lines.collect();
    if body.iter().any(|line| hides(line)) {
        return None;
    }
    let body = body.join("\n");
    let body = body.trim();
    body.strip_prefix("Reason: ")
        .unwrap_or(body)
        .clone_into(&mut record.entry.reason);
    Some(record)
}

fn derived_id(title: &str) -> String {
    let digest = Sha256::digest(title.as_bytes());
    format!("M-{:02x}{:02x}", digest[0], digest[1])
}

/// The section of a record, with a blank line at its end.
pub(crate) fn render(record: &Record) -> String {
    let entry = &record.entry;
    let mut text = format!(
        "## {}: {}\n\n- Kind: {}\n- Status: {}\n- Date: {}\n- Confidence: {}\n",
        entry.id,
        entry.title,
        entry.kind.as_str(),
        entry.status.as_str(),
        entry.date,
        entry.confidence.as_str(),
    );
    let optional = [
        ("Source", record.source.as_deref()),
        ("Supersedes", record.supersedes.as_deref()),
        ("Pinned", entry.pinned.then_some("yes")),
    ];
    for (key, value) in optional {
        if let Some(value) = value {
            text.push_str(&format!("- {key}: {value}\n"));
        }
    }
    text.push('\n');
    if !entry.reason.is_empty() {
        text.push_str(&format!("Reason: {}\n\n", entry.reason));
    }
    text
}

/// The lines of a section without its `Superseded by` field and its blank end. Two history sections with the same
/// lines record the same entry.
pub(crate) fn unlinked(section: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(section);
    let mut lines: Vec<String> = text
        .lines()
        .map(|line| line.trim_end().to_owned())
        .filter(|line| metadata(line).is_none_or(|(key, _)| key != "Superseded by"))
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// A readable section as it goes to the history: its status is superseded, and it names its replacement when there
/// is one. Every other line stays as it is.
pub(crate) fn retire(section: &[u8], by: Option<&str>) -> Vec<u8> {
    let lines: Vec<&[u8]> = section.split_inclusive(|byte| *byte == b'\n').collect();
    let end: &[u8] = if lines.first().is_some_and(|line| line.ends_with(b"\r\n")) {
        b"\r\n"
    } else {
        b"\n"
    };
    let text = |line: &[u8]| String::from_utf8_lossy(line).trim_end().to_owned();
    let start = 1 + lines
        .iter()
        .skip(1)
        .take_while(|line| text(line).is_empty())
        .count();
    let count = lines[start.min(lines.len())..]
        .iter()
        .take_while(|line| metadata(&text(line)).is_some())
        .count();
    let mut status = b"- Status: superseded".to_vec();
    status.extend_from_slice(end);
    if let Some(by) = by {
        status.extend_from_slice(format!("- Superseded by: {by}").as_bytes());
        status.extend_from_slice(end);
    }
    let block = start..start + count;
    // With no status line, the new lines go after the metadata, or after the heading when there is none.
    let is =
        |line: &[u8], wanted: &str| metadata(&text(line)).is_some_and(|(key, _)| key == wanted);
    let replaced = block.clone().find(|&i| is(lines[i], "Status"));
    let after = if count == 0 { 0 } else { block.end - 1 };
    let mut out = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if Some(index) == replaced {
            out.extend_from_slice(&status);
            continue;
        }
        if block.contains(&index) && is(line, "Superseded by") {
            continue;
        }
        out.extend_from_slice(line);
        if replaced.is_none() && index == after {
            if !line.ends_with(b"\n") {
                out.extend_from_slice(end);
            }
            out.extend_from_slice(&status);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = "## M-7f3a: Write module-level tests\n\n- Kind: style\n- Status: active\n\
        - Date: 2026-12-28\n- Confidence: chosen\n- Source: session c5b1df94\n- Supersedes: M-19bc\n\
        - Pinned: yes\n\nReason: Flat files.\nRejected: classes.\n\n";

    fn read(section: &str) -> Option<Record> {
        parse(section.as_bytes(), Tier::Project, Status::Active)
    }

    #[test]
    fn an_entry_round_trips_byte_for_byte() {
        let record = read(FULL).expect("readable");
        assert_eq!(record.entry.id, "M-7f3a");
        assert_eq!(record.entry.reason, "Flat files.\nRejected: classes.");
        assert_eq!(render(&record), FULL);
    }

    #[test]
    fn a_hand_written_heading_is_a_stated_entry_with_a_stable_id() {
        let entry = read("## Use tabs\n\nBecause I like them.\n")
            .expect("readable")
            .entry;
        assert_eq!(entry.confidence, Confidence::Stated);
        assert_eq!(entry.title, "Use tabs");
        assert_eq!(entry.reason, "Because I like them.");
        assert!(is_id(&entry.id), "{}", entry.id);
        assert_eq!(
            read("## Use tabs\r\n").expect("readable").entry.id,
            entry.id
        );
    }

    #[test]
    fn an_unknown_value_makes_a_section_unreadable() {
        assert!(read("## M-0001: a\n\n- Confidence: guessed\n").is_none());
        assert!(read("## M-0001: a\n\n- Status: maybe\n").is_none());
        assert!(parse(b"## \xff\n", Tier::Global, Status::Active).is_none());
    }

    #[test]
    fn field_names_match_in_any_letter_case() {
        let entry = read("## M-0001: a\n\n- kind: style\n- CONFIDENCE: Inferred\n- pinned: yes\n")
            .expect("readable")
            .entry;
        assert_eq!(
            (entry.kind, entry.confidence, entry.pinned),
            (Kind::Style, Confidence::Inferred, true)
        );
        assert_eq!(
            retire(
                b"## a\n- status: active\n- superseded BY: M-0003\n",
                Some("M-0002")
            ),
            b"## a\n- Status: superseded\n- Superseded by: M-0002\n"
        );
    }

    #[test]
    fn a_hiding_field_below_the_metadata_makes_a_section_unreadable() {
        for line in ["- Confidence: inferred", "- status: SUPERSEDED"] {
            for head in ["## a\n\n- Kind: style\n\nReason: x\n", "## a\n\nbody\n\n"] {
                assert!(read(&format!("{head}{line}\n")).is_none(), "{head}{line}");
            }
        }
        let record =
            read("## a\n\nbody\n- Status: active\n- Confidence: chosen\n").expect("readable");
        assert!(record.entry.reason.contains("- Confidence: chosen"));
    }

    #[test]
    fn a_byte_order_mark_stays_in_the_header() {
        let file = b"\xef\xbb\xbf## a\n## b\n";
        let (header, sections) = split(file);
        assert_eq!(header, b"\xef\xbb\xbf");
        assert_eq!(sections, [&b"## a\n"[..], &b"## b\n"[..]]);
    }

    #[test]
    fn sections_keep_every_byte() {
        let file = b"# H\r\n\r\n## a\r\n\xff\n## b\n### c\n";
        let (header, sections) = split(file);
        assert_eq!(sections, [&b"## a\r\n\xff\n"[..], &b"## b\n### c\n"[..]]);
        assert_eq!([header, &sections.concat()].concat(), file);
    }

    #[test]
    fn retiring_a_section_changes_only_its_status_lines() {
        let section = "## M-0001: a\r\n\r\n- Kind: style\r\n- Status: active\r\n- Date: d\r\n\r\n- Status: x\r\n";
        assert_eq!(
            retire(section.as_bytes(), Some("M-0002")),
            section
                .replacen(
                    "- Status: active\r\n",
                    "- Status: superseded\r\n- Superseded by: M-0002\r\n",
                    1
                )
                .as_bytes()
        );
        assert_eq!(retire(b"## hand", None), b"## hand\n- Status: superseded\n");
    }
}
