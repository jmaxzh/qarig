use super::*;

fn check(id: &str) -> CheckSpec {
    CheckSpec {
        id: CheckId::new(id),
        title: format!("{id} holds"),
    }
}

/// Known secrets are masked in any file, whatever its encoding; it is kept under the digest of
/// what was copied.
fn room(room: u64) -> Limits {
    Limits {
        file: MAX_EVIDENCE_BYTES,
        all: MAX_EVIDENCE_BYTES_PER_ATTEMPT,
        room,
    }
}

#[test]
fn secrets_are_masked_in_every_file() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let copies = dir.path().join("evidence");
    let redactor = Redactor::default();
    redactor.add("s3cret-token");
    let copied = |name: &str, content: &[u8]| {
        let source = dir.path().join(name);
        std::fs::write(&source, content).unwrap_or_else(|e| panic!("{e}"));
        let copied =
            copy(&source, &copies, room(4 << 20), &redactor).unwrap_or_else(|e| panic!("{e}"));
        let bytes = std::fs::read(copies.join(copied.sha256.to_hex()));
        let bytes = bytes.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(Sha256Digest::of(&bytes), copied.sha256);
        assert_eq!(bytes.len() as u64, copied.size);
        bytes
    };
    let text = copied("a.log", b"token=s3cret-token end");
    assert!(!String::from_utf8_lossy(&text).contains("s3cret-token"));
    let data = b"\x89PNG\xff no secret";
    assert_eq!(copied("a.png", data), data);
    // Not UTF-8, as a log cut inside a character or one in another encoding.
    assert_eq!(
        copied("b.log", b"\xc4\xe3 s3cret-token"),
        b"\xc4\xe3 ************"
    );
    let wide = |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    let masked = copied("c.log", &wide("x s3cret-token y"));
    assert_eq!(masked.len(), wide("x s3cret-token y").len());
    assert!(!masked.windows(8).any(|w| w == &wide("cret")[..]));
    // Across two reads.
    let mut long = vec![b'a'; COPY_CHUNK as usize - 5];
    long.extend(b"s3cret-token");
    long.extend(vec![b'b'; COPY_CHUNK as usize]);
    let masked = copied("d.log", &long);
    assert_eq!(masked.len(), long.len());
    assert!(!masked.contains(&b's') && !masked.contains(&b't'));
    // No half-written file is left.
    let names: Vec<String> = std::fs::read_dir(&copies)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.len() == 5 && names.iter().all(|n| n.len() == 64),
        "{names:?}"
    );
}

#[test]
fn the_room_for_evidence_is_limited() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let source = dir.path().join("a.bin");
    std::fs::write(&source, [0xff; 100]).unwrap_or_else(|e| panic!("{e}"));
    let error = copy(&source, dir.path(), room(99), &Redactor::default()).err();
    assert!(error.is_some_and(|e| e.to_string().contains("all files of a job")));
}

#[test]
fn the_agent_is_told_what_to_report_and_how() {
    let text = instructions(&[check("A1"), check("A2")], true);
    for part in [
        "- A1: A1 holds\n- A2: A2 holds",
        "tools.mcp__qarig_report__report_checks",
        "`baseline`",
        "`untested`",
        "tools.mcp__qarig_report__ask",
    ] {
        assert!(text.contains(part), "{part}");
    }
    assert!(reminder(&[CheckId::new("A2")]).contains("no result yet: A2."));
    // Codex shows the model only the server's instructions.
    assert!(
        INSTRUCTIONS
            .contains("report_checks {results: [{id, status, observation, untested, evidence}]}")
    );
}
