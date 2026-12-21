use super::*;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

fn field(kind: &[u8; 4], value: &[u8]) -> Vec<u8> {
    [kind.as_slice(), &(value.len() as u16).to_le_bytes(), value].concat()
}

fn frame(kind: &[u8; 4], id: u32, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut data = vec![0; 24];
    data[..4].copy_from_slice(kind);
    let size = body.len() as u32 + if kind == b"GRUP" { 24 } else { 0 };
    data[4..8].copy_from_slice(&size.to_le_bytes());
    data[8..12].copy_from_slice(&flags.to_le_bytes());
    data[12..16].copy_from_slice(&id.to_le_bytes());
    data.extend_from_slice(body);
    data
}

fn hedr(count: u32) -> Vec<u8> {
    let mut data = [0; 12];
    data[4..8].copy_from_slice(&count.to_le_bytes());
    field(b"HEDR", &data)
}

fn esm(masters: &[&str], ids: &[u32]) -> Vec<u8> {
    let mut fields = hedr(ids.len() as u32 + 1);
    for &name in masters {
        fields.extend(field(b"MAST", format!("{name}\0").as_bytes()));
        fields.extend(field(b"DATA", &[0; 8]));
    }
    let mut body = Vec::new();
    for &id in ids {
        body.extend(frame(b"WEAP", id, 0, &[23; 5]));
    }
    [
        frame(b"TES4", 0, u32::from(masters.is_empty()), &fields),
        frame(b"GRUP", 0, 0, &body),
    ]
    .concat()
}

fn read(bytes: &[u8]) -> io::Result<(usize, u64)> {
    let mut input = BufReader::with_capacity(17, Cursor::new(bytes));
    let len = bytes.len() as u64;
    let (_, start) = reader::metadata(&mut input, len)?;
    let mut count = 0;
    let groups = reader::scan(&mut input, start, len, |_| {
        count += 1;
        Ok(())
    })?;
    Ok((count, groups))
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> io::Result<Self> {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "rengine-plugins-{}-{}",
            std::process::id(),
            NUMBER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path)?;
        let files = Self(path);
        fs::create_dir(files.data())?;
        Ok(files)
    }

    fn data(&self) -> PathBuf {
        self.0.join("Data")
    }
    fn put(&self, name: &str, bytes: Vec<u8>) -> io::Result<()> {
        fs::write(self.data().join(name), bytes)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn equal_local_ids_belong_to_different_plugins() -> io::Result<()> {
    let f = Fixture::new()?;
    f.put("A.esm", esm(&[], &[42]))?;
    f.put("B.esm", esm(&[], &[42]))?;
    f.put("C.esp", esm(&["A.esm", "B.esm"], &[0x0200002a]))?;
    let inv = collect(&f.data())?;
    assert_eq!(inv.records.len(), 3);
    assert!(inv.report()?.forms.is_empty());
    Ok(())
}

#[test]
fn permutations_of_masters_resolve_before_grouping() -> io::Result<()> {
    let f = Fixture::new()?;
    f.put("A.esm", esm(&[], &[42]))?;
    f.put("B.esm", esm(&[], &[42]))?;
    f.put("C.esp", esm(&["B.esm", "a.ESM"], &[0x0100002a]))?;
    f.put("D.esp", esm(&["a.ESM", "B.esm"], &[42]))?;
    let inv = collect(&f.data())?;
    let report = inv.report()?;
    assert_eq!(report.forms.len(), 1);
    let form = &report.forms[0];
    assert_eq!((form.origin, form.object), (0, 42));
    assert_eq!(
        form.versions
            .iter()
            .map(|r| (r.slot, r.source))
            .collect::<Vec<_>>(),
        vec![(0, 0), (1, 2), (0, 3)]
    );
    Ok(())
}

#[test]
fn invalid_slot_and_null_id_are_never_guessed() -> io::Result<()> {
    let f = Fixture::new()?;
    f.put("Base.ESM", esm(&[], &[42, 0, 0x0100002a, 0xff00002a]))?;
    let inv = collect(&f.data())?;
    assert_eq!((inv.plugins[0].null_ids, inv.plugins[0].unresolved), (1, 2));
    assert_eq!(inv.records.len(), 1);
    assert!(inv.report()?.forms.is_empty());
    Ok(())
}

#[test]
fn partial_plugin_contributes_no_records() -> io::Result<()> {
    let f = Fixture::new()?;
    f.put("Base.esm", esm(&[], &[1]))?;
    let mut invalid = esm(&["Base.esm"], &[1]);
    invalid.extend([0; 17]);
    f.put("Broken.esp", invalid)?;
    f.put("Child.esp", esm(&["Broken.esp"], &[]))?;
    let inv = collect(&f.data())?;
    assert_eq!(inv.records.len(), 1);
    assert!(inv.plugins[0].problem.is_none());
    assert!(inv.plugins[1].problem.is_some());
    assert!(
        inv.plugins[2]
            .problem
            .as_ref()
            .unwrap()
            .contains("indisponible")
    );
    Ok(())
}

#[test]
fn orphaned_overrides_deleted_records_and_duplicates_are_retained() -> io::Result<()> {
    let f = Fixture::new()?;
    let mut bytes = esm(&[], &[3, 3]);
    bytes.extend(frame(b"DOOR", 2, 0x20, &[]));
    f.put("Base.esm", bytes)?;
    f.put("Mod.esp", esm(&["Base.esm"], &[7]))?;
    let inv = collect(&f.data())?;
    let data = inv.report()?;
    assert_eq!(data.forms.len(), 3);
    assert!(data.forms[0].versions[0].deleted);
    assert_eq!(data.forms[1].versions.len(), 2);
    assert_eq!(data.forms[2].versions[0].source, 1);
    Ok(())
}

#[test]
fn nested_groups_end_exactly_and_compressed_bodies_are_skipped() -> io::Result<()> {
    let rec = frame(b"STAT", 8, 0x40000, &[0x55; 1025]);
    let group = frame(b"GRUP", 0, 0, &frame(b"GRUP", 6, 0, &rec));
    let data = [frame(b"TES4", 0, 1, &hedr(4)), group, rec].concat();
    assert_eq!(read(&data)?, (2, 2));
    Ok(())
}

#[test]
fn a_child_cannot_consume_bytes_from_the_following_group() {
    let head = frame(b"TES4", 0, 1, &hedr(4));
    let mut group = frame(b"GRUP", 0, 0, &frame(b"STAT", 1, 0, &[0; 7]));
    group[28..32].copy_from_slice(&14u32.to_le_bytes());
    group.extend(frame(b"GRUP", 0, 0, &[]));
    assert!(read(&[head, group].concat()).is_err());
}

#[test]
fn malformed_sizes_truncations_and_deep_nesting_fail_cleanly() {
    let bytes = esm(&["Abc.esm"], &[1, 2, 3]);
    let start = 24 + u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    for cut in 0..bytes.len() {
        if cut != start {
            assert!(read(&bytes[..cut]).is_err(), "coupure {cut}");
        }
    }
    for size in [0u32, 1, 23, 25, u32::MAX] {
        let mut bad = bytes.clone();
        bad[start + 4..start + 8].copy_from_slice(&size.to_le_bytes());
        assert!(read(&bad).is_err());
    }
    let mut data = Vec::new();
    for _ in 0..129 {
        data = frame(b"GRUP", 0, 0, &data);
    }
    assert!(read(&[bytes[..start].to_vec(), data].concat()).is_err());
    for broken in [
        frame(b"TES4", 0, 0, &[]),
        frame(b"TES4", 0, 0x40000, &hedr(0)),
        frame(b"STAT", 0, 0, &hedr(0)),
        frame(b"TES4", 0, 0, &[1, 2, 3]),
    ] {
        assert!(read(&broken).is_err());
    }
}

#[test]
fn extended_and_windows_1252_master_names() -> io::Result<()> {
    let mut fields = hedr(0);
    let name = b"\xc9t\xe9.esm\0";
    fields.extend(field(b"XXXX", &(name.len() as u32).to_le_bytes()));
    fields.extend(field(b"MAST", &[]));
    fields.extend(name);
    let bytes = frame(b"TES4", 0, 0, &fields);
    let (h, _) = reader::metadata(&mut bytes.as_slice(), bytes.len() as u64)?;
    assert_eq!(h.masters, ["Été.esm"]);
    Ok(())
}

#[test]
fn large_report_embeds_a_lossless_gzip_stream() -> io::Result<()> {
    use std::io::Read;
    let f = Fixture::new()?;
    let ids: Vec<_> = (1..=5000).collect();
    f.put("Base.esm", esm(&[], &ids))?;
    f.put("Remplacements.esp", esm(&["Base.esm"], &ids))?;
    let inv = collect(&f.data())?;
    let report = inv.report()?;
    let mut page = Vec::new();
    report.write(&mut page, true)?;
    let page = std::str::from_utf8(&page).unwrap();
    let json = page
        .split_once("id=\"inventory\" type=\"application/json\">")
        .unwrap()
        .1
        .split_once("</script>")
        .unwrap()
        .0;
    let data: serde_json::Value = serde_json::from_str(json)?;
    let hex = data["gzip_hex"]
        .as_str()
        .expect("le grand rapport doit être comprimé");
    let compressed: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let mut plain = Vec::new();
    flate2::read::GzDecoder::new(&compressed[..]).read_to_end(&mut plain)?;
    assert_eq!(plain, serde_json::to_vec(&report)?);
    assert!(page.len() < plain.len() / 3);
    Ok(())
}

#[test]
fn duplicate_and_unsafe_masters_are_invalid() {
    for names in [
        &["A.esm", "a.ESM"][..],
        &["../A.esm"],
        &[""],
        &["x\0b.esm"],
        &["C:\\Mod.esp"],
    ] {
        assert!(read(&esm(names, &[])).is_err());
    }
    for suffix in [
        field(b"MAST", b"Base.esm"),
        b"MAST\x07\x00X".to_vec(),
        field(b"HEDR", &[0; 12]),
        field(b"XXXX", &[1; 3]),
        field(b"XXXX", &[1; 4]),
    ] {
        let data = frame(b"TES4", 0, 1, &[hedr(0), suffix].concat());
        assert!(read(&data).is_err());
    }
}

#[test]
fn the_last_local_slot_is_reserved_for_the_plugin() {
    let names: Vec<_> = (0..255).map(|i| format!("M{i}.esm")).collect();
    let masters: Vec<_> = names.iter().map(String::as_str).collect();
    assert!(read(&esm(&masters[..254], &[0xfe00_0001])).is_ok());
    assert!(read(&esm(&masters, &[])).is_err());
    for signature in [b"TES4", b"A\0BC", b"\xffXYZ"] {
        let mut bytes = frame(b"TES4", 0, 1, &hedr(1));
        bytes.extend(frame(signature, 42, 0, &[]));
        assert!(read(&bytes).is_err());
    }
}

#[test]
fn an_incomplete_copy_cannot_be_mistaken_for_a_stable_snapshot() -> io::Result<()> {
    let f = Fixture::new()?;
    f.put("A.esm", esm(&[], &[1]))?;
    f.put("Notes.txt", vec![7])?;
    let (initial, skipped) = snapshot(&f.data())?;
    assert_eq!(initial.len(), 1);
    assert_eq!(skipped, 0);
    f.put("A.esm", esm(&[], &[1, 2]))?;
    let result = collect_snapshot(&f.data(), initial, skipped);
    assert!(result.err().unwrap().to_string().contains("modifiés"));
    let (initial, skipped) = snapshot(&f.data())?;
    f.put("B.esp", esm(&["A.esm"], &[1]))?;
    assert!(collect_snapshot(&f.data(), initial, skipped).is_err());
    assert_eq!(collect(&f.data())?.report()?.forms.len(), 1);
    Ok(())
}

#[cfg(unix)]
#[test]
fn invalid_unicode_is_reported_without_lossy_name_matching() -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let f = Fixture::new()?;
    let name = std::ffi::OsStr::from_bytes(b"invalid-\xff.esp");
    fs::write(f.data().join(name), esm(&[], &[]))?;
    assert_eq!(
        snapshot(&f.data()).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    Ok(())
}

#[test]
fn bad_dependencies_do_not_block_an_independent_component() -> io::Result<()> {
    let f = Fixture::new()?;
    for (name, master) in [("A", "B"), ("B", "A"), ("C", "C"), ("D", "X"), ("E", "D")] {
        f.put(
            &format!("{name}.esp"),
            esm(&[&format!("{master}.esp")], &[]),
        )?;
    }
    f.put("F.esm", esm(&[], &[]))?;
    let inv = collect(&f.data())?;
    for p in &inv.plugins[..3] {
        assert_eq!(p.problem.as_deref(), Some("Cycle de dépendances"));
    }
    assert!(inv.plugins[3].problem.as_ref().unwrap().contains("absent"));
    assert!(
        inv.plugins[4]
            .problem
            .as_ref()
            .unwrap()
            .contains("indisponible")
    );
    assert!(inv.plugins[5].problem.is_none());
    Ok(())
}

#[test]
fn master_flag_dates_and_hoisting_are_respected() -> io::Result<()> {
    let f = Fixture::new()?;
    for (name, master, age) in [
        ("A.esp", false, 1),
        ("B.esp", true, 3),
        ("C.esm", false, 2),
        ("D.esp", false, 2),
    ] {
        let mut bytes = if master {
            esm(&["C.esm"], &[])
        } else {
            esm(&[], &[])
        };
        bytes[8] = u8::from(master);
        f.put(name, bytes)?;
        let file = File::options().write(true).open(f.data().join(name))?;
        file.set_modified(
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_650_000_000 + age),
        )?;
    }
    let inv = collect(&f.data())?;
    assert_eq!(inv.by_date, [1, 0, 3, 2]);
    assert_eq!(inv.order, [2, 1, 0, 3]);
    Ok(())
}

#[test]
fn independent_reports_are_create_only_and_exclude_directories() -> io::Result<()> {
    let f = Fixture::new()?;
    let out = f.0.join("rapport.JSON");
    assert!(audit(&f.data(), &out).is_err());
    f.put("A.esm", esm(&[], &[7]))?;
    fs::create_dir(f.data().join("Ignore.esp"))?;
    assert!(audit(&f.data(), &f.data().join("rapport.json")).is_err());
    assert!(audit(&f.data(), &f.0.join("fichier.txt")).is_err());
    audit(&f.data(), &out)?;
    let bytes = fs::read(&out)?;
    let report: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(report["skipped"], 1);
    assert_eq!(report["plugins"][0]["records"], 1);
    assert!(audit(&f.data(), &out).is_err());
    assert_eq!(fs::read(&out)?, bytes);
    Ok(())
}

#[test]
fn html_does_not_interpret_a_name_as_markup() -> io::Result<()> {
    let f = Fixture::new()?;
    f.put("A.esp", esm(&["<script>.esm"], &[1]))?;
    let out = f.0.join("rapport.html");
    audit(&f.data(), &out)?;
    let text = fs::read_to_string(out)?;
    assert!(!text.contains("<script>.esm"));
    assert!(text.contains(r"\u003cscript>.esm"));
    assert!(!text.contains("<!--INVENTAIRE-->"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn ambiguous_case_is_never_chosen_by_directory_iteration() -> io::Result<()> {
    let f = Fixture::new()?;
    f.put("A.esm", esm(&[], &[1]))?;
    f.put("a.ESM", esm(&[], &[1]))?;
    if fs::read_dir(f.data())?.count() < 2 {
        return Ok(());
    }
    f.put("Mod.esp", esm(&["a.esm"], &[1]))?;
    std::os::unix::fs::symlink(f.data().join("A.esm"), f.data().join("Lien.esm"))?;
    let inv = collect(&f.data())?;
    assert_eq!(inv.skipped, 1);
    assert_eq!(inv.plugins.len(), 3);
    assert!(inv.plugins.iter().all(|p| p.problem.is_some()));
    Ok(())
}
