//! The permissions table in Cargo.toml, and the object file that carries it.

use build_support::{manifest, object};

const HEAD: &str = "[package]\nname = \"x\"\nversion = \"0.1.0\"\n";

fn requests(toml: &str) -> Result<Option<Vec<u8>>, String> {
    manifest(&format!("{HEAD}{toml}")).map(|m| m.map(|m| m.requests))
}

#[test]
fn reads_the_permissions() {
    assert_eq!(requests(""), Ok(None), "no [package.metadata.kiln]: no manifest");
    assert_eq!(requests("[package.metadata.kiln]\n"), Ok(None));
    let m = manifest(&format!(
        "{HEAD}[package.metadata.kiln]\npermissions = [{{ name = \"random\" }}, {{ name = \"network\", reason = \"to talk\" }}]\n"
    ))
    .unwrap()
    .unwrap();
    // Sorted by number: network (1), then random (7); network's reason in the strings.
    assert_eq!(m.requests.len(), 2 * kx::REQUEST_SIZE);
    assert_eq!((m.requests[0], m.requests[8]), (1, 7));
    assert_eq!(m.strings, b"to talk");
}

#[test]
fn refuses_bad_tables() {
    let err = |t: &str| requests(&format!("[package.metadata.kiln]\n{t}\n")).unwrap_err();
    assert!(err("permissions = [{ name = \"network\" }]").contains("needs a reason"));
    assert!(err("permissions = [{ name = \"wifi\", reason = \"x\" }]").contains("no permission 'wifi'"));
    assert!(err("permissions = [{ name = \"clock\", why = \"x\" }]").contains("unknown key 'why'"));
    assert!(err("permissions = \"network\"").contains("not a list"));
    assert!(err("perms = []").contains("unknown key 'perms'"));
    assert!(err("permissions = [{ reason = \"x\" }]").contains("without a name"));
}

#[test]
fn object_holds_one_unloaded_section() {
    let o = object(".kx.manifest", b"KXM2hello");
    let u16_ = |at: usize| u16::from_le_bytes(o[at..at + 2].try_into().unwrap()) as usize;
    let u64_ = |at: usize| u64::from_le_bytes(o[at..at + 8].try_into().unwrap()) as usize;
    assert_eq!(&o[..4], b"\x7fELF");
    assert_eq!((u16_(0x10), u16_(0x12), u16_(0x3C), u16_(0x3E)), (1, 0x3E, 3, 2), "ET_REL, x86_64, 3 sections, names in 2");
    let sh = u64_(0x28);
    let ours = sh + 64;
    assert_eq!(u64_(ours + 8), 0, "not SHF_ALLOC");
    let (off, size) = (u64_(ours + 0x18), u64_(ours + 0x20));
    assert_eq!(&o[off..off + size], b"KXM2hello");
    let names = u64_(sh + 128 + 0x18);
    let name = u32::from_le_bytes(o[ours..ours + 4].try_into().unwrap()) as usize;
    assert!(o[names + name..].starts_with(b".kx.manifest\0"));
}
