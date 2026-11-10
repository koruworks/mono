// SPDX-License-Identifier: MPL-2.0

//! Opt-in Windows background-read probe. Creates fresh retained fixtures only
//! below this checkout's target directory; never run by cargo test.

#[cfg(windows)]
#[path = "../src/composition/directory_fs.rs"]
mod directory_fs;

#[cfg(windows)]
fn main() {
    use koru_api_gateway_core::directory_roots::DirectoryFs;
    use koru_api_wire::directory_roots::*;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt, symlink_dir, symlink_file};
    use std::{
        fs,
        path::Path,
        time::{Instant, SystemTime, UNIX_EPOCH},
    };

    assert_eq!(
        std::env::args().skip(1).collect::<Vec<_>>(),
        ["--isolated-fixture"]
    );
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let target = fs::canonicalize(target).unwrap();
    let plain = |path: &Path| {
        let metadata = fs::symlink_metadata(path).unwrap();
        assert!(
            metadata.is_dir() && metadata.file_attributes() & 0x400 == 0,
            "fixture parent must be an ordinary directory: {}",
            path.display()
        );
    };
    for ancestor in target.ancestors() {
        plain(ancestor);
    }
    let base = target.join("directory-index-probes");
    match fs::create_dir(&base) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => plain(&base),
        Err(error) => panic!("create fixture base: {error}"),
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let fixture = base.join(format!("{nonce}-{}", std::process::id()));
    fs::create_dir(&fixture).unwrap();
    println!("retained_fixture={}", fixture.display());
    let root_path = fixture.join("root");
    fs::create_dir(&root_path).unwrap();
    let port = directory_fs::NativeDirectoryFs;
    let (canonical, identity) = port
        .identify(&DirectoryPath::from_path(&root_path))
        .unwrap();
    let root = DirectoryRoot {
        id: DirectoryRootId::new(),
        workspace: WorkspaceId::new(),
        path: canonical,
        identity,
        position: 0,
        blocked_by: None,
    };
    let relative = |path: &str| DirectoryPath::from_path(Path::new(path));
    let budget = directory_fs::indexing::MAX_INDEX_BYTES as usize;
    let mut rows = Vec::new();
    for (name, size, expected) in [
        ("two-mib", 2 * 1024 * 1024, true),
        ("five-mib", budget, true),
        ("over-five-mib", budget + 1, false),
    ] {
        let mut bytes = vec![b'a'; size];
        bytes[..3].copy_from_slice(b"\xef\xbb\xbf");
        fs::write(root_path.join(name), &bytes).unwrap();
        let mut samples = Vec::new();
        for _ in 0..10 {
            let start = Instant::now();
            let result = port.read_index_text(&root, &relative(name)).unwrap();
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(result.is_some(), expected);
            if let Some(result) = result {
                assert_eq!(result.bytes, bytes);
            }
        }
        samples.sort_by(f64::total_cmp);
        println!(
            "{name} bytes={size} median_ms={:.3} max_ms={:.3}",
            samples[5], samples[9]
        );
        rows.push(serde_json::json!({"name":name,"bytes":size,"median_ms":samples[5],"max_ms":samples[9]}));
    }
    fs::write(
        root_path.join("extensionless日"),
        "\u{feff}日本語 e\u{301}\r\nالعربية\r",
    )
    .unwrap();
    let raw = port
        .read_index_text(&root, &relative("extensionless日"))
        .unwrap()
        .unwrap();
    assert_eq!(
        raw.bytes,
        fs::read(root_path.join("extensionless日")).unwrap()
    );
    assert_eq!(
        raw.revision,
        port.index_revision(&root, &relative("extensionless日"))
            .unwrap()
    );
    assert_eq!(
        raw.bytes,
        port.read_file(&root, &relative("extensionless日"))
            .unwrap()
            .bytes
    );
    fs::write(root_path.join("many-lines"), vec![b'\n'; 2500]).unwrap();
    assert!(
        port.read_index_text(&root, &relative("many-lines"))
            .unwrap()
            .is_some()
    );
    assert!(port.read_file(&root, &relative("many-lines")).is_err());
    for (name, bytes) in [
        ("binary", &b"text\0binary"[..]),
        ("invalid-utf8", &[0xff, 0xfe][..]),
    ] {
        fs::write(root_path.join(name), bytes).unwrap();
        assert!(
            port.read_index_text(&root, &relative(name))
                .unwrap()
                .is_none()
        );
        assert!(
            port.entries(&root, &relative(""))
                .unwrap()
                .entries
                .iter()
                .any(|entry| entry.name == name)
        );
    }
    fs::write(root_path.join(".env"), "secret").unwrap();
    assert_eq!(
        port.read_index_text(&root, &relative(".env"))
            .unwrap_err()
            .code,
        "not_found"
    );
    assert_eq!(
        port.read_index_text(&root, &relative("absent"))
            .unwrap_err()
            .code,
        "not_found"
    );
    assert!(port.read_index_text(&root, &relative("../escape")).is_err());
    fs::create_dir(root_path.join("nested")).unwrap();
    fs::write(root_path.join("nested/changed"), "was included").unwrap();
    let ignore_changed =
        directory_fs::indexing::read_observed(&root, &relative("nested/changed"), || {
            fs::write(root_path.join("nested/.gitignore"), "changed\n").unwrap();
            Ok(())
        })
        .unwrap_err();
    assert_eq!(ignore_changed.code, "not_found");
    fs::write(root_path.join("metadata"), "unchanged bytes").unwrap();
    let metadata_changed =
        directory_fs::indexing::read_observed(&root, &relative("metadata"), || {
            let file = fs::OpenOptions::new()
                .access_mode(0x100)
                .share_mode(7)
                .open(root_path.join("metadata"))
                .unwrap(); // FILE_WRITE_ATTRIBUTES only.
            file.set_times(
                fs::FileTimes::new().set_modified(UNIX_EPOCH + std::time::Duration::from_secs(2)),
            )
            .unwrap();
            Ok(())
        })
        .unwrap_err();
    assert_eq!(metadata_changed.code, "changed_on_disk");
    fs::write(root_path.join("locked"), "kept").unwrap();
    directory_fs::indexing::read_observed(&root, &relative("locked"), || {
        assert!(fs::rename(root_path.join("locked"), root_path.join("moved")).is_err());
        assert!(fs::write(root_path.join("locked"), "overwrite").is_err());
        Ok(())
    })
    .unwrap()
    .unwrap();
    assert_eq!(fs::read(root_path.join("locked")).unwrap(), b"kept");
    let external = fixture.join("outside");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("data"), "not indexed").unwrap();
    let mut links_verified = 0;
    for (link, result) in [
        (
            "file-link",
            symlink_file(external.join("data"), root_path.join("file-link")),
        ),
        (
            "dir-link",
            symlink_dir(&external, root_path.join("dir-link")),
        ),
    ] {
        match result {
            Ok(()) => {
                let target = if link == "dir-link" {
                    "dir-link/data"
                } else {
                    link
                };
                assert_eq!(
                    port.read_index_text(&root, &relative(target))
                        .unwrap_err()
                        .code,
                    "unsupported_file"
                );
                links_verified += 1;
            }
            Err(error) => println!("pending_{link}={error}"),
        }
    }
    let evidence = serde_json::json!({
        "scope":"Windows native background content reads, not index throughput",
        "timings":rows,"symlink_cases_verified":links_verified,
        "checks":["raw UTF-8/BOM","extensionless Unicode","no editor line limit","binary name-only",
            "dotfile exclusion","missing explicit error","escape refusal","ignore change before publication",
            "metadata change before publication","deny write/delete while reading"],
        "provider_no_hydration":"pending real-provider human proof; no provider configuration changed"
    });
    fs::write(
        fixture.join("evidence.json"),
        serde_json::to_vec_pretty(&evidence).unwrap(),
    )
    .unwrap();
    println!("PASS; real cloud-provider behavior remains pending");
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Windows-only native background indexing probe");
}
