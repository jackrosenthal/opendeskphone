//! The compiler's command line, on small modules of textual IR.

use std::path::PathBuf;
use std::process::Command;

const HEAD: &str = "target datalayout = \"e-m:e-p:16:16-i32:16-i64:16-f32:16-f64:16-a:8-n8:16-S16\"\n\
                    target triple = \"msp430\"\n";

#[derive(Debug)]
struct Output {
    asm: String,
    map: String,
}

fn compile(test: &str, ir: &str, args: &[&str]) -> Result<Output, String> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
    std::fs::create_dir_all(&dir).unwrap();
    let path = |name: &str| dir.join(name);
    std::fs::write(
        path("in.ll"),
        format!("{HEAD}{}", ir.replace(") {", ") null_pointer_is_valid {")),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_carmel-cc"))
        .arg(path("in.ll"))
        .arg("-o")
        .arg(path("out.s"))
        .arg("--map")
        .arg(path("out.map"))
        .args(args)
        .output()
        .unwrap();
    if !out.status.success() {
        return Err(String::from_utf8(out.stderr).unwrap());
    }
    Ok(Output {
        asm: std::fs::read_to_string(path("out.s")).unwrap(),
        map: std::fs::read_to_string(path("out.map")).unwrap(),
    })
}

const CALLER: &str = "
define i16 @helper(i16 %x) {
  %y = add i16 %x, 3
  ret i16 %y
}
define i16 @entry(i16 %x) {
  %y = call i16 @helper(i16 %x)
  %z = mul i16 %y, %y
  ret i16 %z
}
";

/// `addr name size` of a function's map line.
fn row(map: &str, name: &str) -> Option<(u32, u32)> {
    map.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(' ').collect();
        (fields[1] == name).then(|| {
            (
                u32::from_str_radix(fields[0], 16).unwrap(),
                fields[2].parse().unwrap(),
            )
        })
    })
}

#[test]
fn placement() {
    let plain = compile("placement", CALLER, &["--root", "entry"]).unwrap();
    let placed = compile(
        "placement",
        CALLER,
        &["--root", "entry", "--place", "entry=0x7000"],
    )
    .unwrap();
    let (at, size) = row(&placed.map, "entry").unwrap();
    assert_eq!(at, 0x7000);
    assert_eq!(size, row(&plain.map, "entry").unwrap().1);
    assert_eq!(row(&placed.map, "helper").unwrap().0, 0x6000);
    assert!(placed.asm.contains("\t.org 0x7000\n\t// entry\nentry:\n"));
    assert!(placed.asm.contains("call.48 helper,#0"));
    carmel::layout(&placed.asm).unwrap();
}

#[test]
fn placement_errors() {
    let run = |place| {
        compile(
            "placement_errors",
            CALLER,
            &["--root", "entry", "--place", place],
        )
    };
    assert!(run("entry=0x7001").unwrap_err().contains("odd"));
    assert!(run("entry=0x6000").unwrap_err().contains("overlaps"));
    assert!(
        run("other=0x7000")
            .unwrap_err()
            .contains("no such function")
    );
}

#[test]
fn define_replaces_a_body() {
    let out = compile(
        "define",
        CALLER,
        &["--root", "entry", "--define", "helper=0x1234"],
    )
    .unwrap();
    assert!(out.asm.contains("call.48 0x1234,#0"));
    assert!(row(&out.map, "helper").is_none());

    // A root is compiled whatever its name defines.
    let out = compile(
        "define",
        CALLER,
        &[
            "--root",
            "entry",
            "--root",
            "helper",
            "--define",
            "helper=0x1234",
        ],
    )
    .unwrap();
    assert!(out.asm.contains("call.48 helper,#0"));
}

const BOUND: &str = "
declare i16 @rom(ptr, i16, i32)
declare i16 @__carmel_ext_read(i16)
declare void @__carmel_ext_write(i16, i16)
define i16 @entry(ptr %p, i16 %n) {
  %y = call i16 @rom(ptr %p, i16 %n, i32 70000)
  %e = call i16 @__carmel_ext_read(i16 126)
  call void @__carmel_ext_write(i16 24, i16 2)
  call void @__carmel_ext_write(i16 17, i16 %y)
  ret i16 %e
}
";

fn bound(test: &str, entry: &str) -> Result<Output, String> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("bindings.toml");
    std::fs::write(&file, format!("[[function]]\n{entry}\n")).unwrap();
    compile(
        test,
        BOUND,
        &["--root", "entry", "--bindings", file.to_str().unwrap()],
    )
}

#[test]
fn bindings() {
    let out = bound(
        "bindings",
        "name = \"rom\"\naddress = 0xa31a\nargs = [\"r4\", \"rn0\", \"a2\"]\nret = \"rn5\"",
    )
    .unwrap();
    for line in [
        "changer.24 r4,r0",
        "move.24 rn0,",
        "call.48 0xa31a,#0",
        ",rn5",
        "move.48 a0l,(ext)0x7e",
        "move.48 (ext)0x18,2",
        "move.48 (ext)0x11,a",
    ] {
        assert!(out.asm.contains(line), "{line} is not in:\n{}", out.asm);
    }
    carmel::layout(&out.asm).unwrap();
}

#[test]
fn binding_errors() {
    let err = |entry| bound("binding_errors", entry).unwrap_err();
    assert!(err("name = \"other\"").contains("no function other"));
    assert!(
        err("name = \"rom\"\naddress = 1\nargs = [\"r4\"]")
            .contains("names 1 argument registers, and the function has 3")
    );
    assert!(
        err("name = \"rom\"\naddress = 1\nargs = [\"r4\", \"rn0\", \"a2l\"]")
            .contains("a value of 32 bits in a2l")
    );
    assert!(
        err("name = \"rom\"\naddress = 1\nret = [\"a0l\", \"a1l\"]")
            .contains("names 2 result registers")
    );
    assert!(
        err("name = \"rom\"\nargs = [\"r4\", \"rn0\", \"a2\"]").contains("undefined function rom")
    );
}

#[test]
fn data_address_0() {
    // A function from a build that takes address 0 for no object.
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("data_address_0");
    std::fs::create_dir_all(&dir).unwrap();
    let ir = "define i16 @entry(ptr %p) {\n  %x = load i16, ptr %p\n  ret i16 %x\n}\n";
    std::fs::write(dir.join("in.ll"), format!("{HEAD}{ir}")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_carmel-cc"))
        .arg(dir.join("in.ll"))
        .arg("-o")
        .arg(dir.join("out.s"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("null_pointer_is_valid")
    );
}

#[test]
fn data_page_write() {
    let ir = "declare void @__carmel_ext_write(i16, i16)
define void @entry() {
  call void @__carmel_ext_write(i16 16, i16 2)
  ret void
}
";
    let err = compile("data_page_write", ir, &["--root", "entry"]).unwrap_err();
    assert!(err.contains("__carmel_page_read"), "{err}");
}

#[test]
fn integer_to_pointer() {
    // What LLVM leaves of a word stored as an integer and loaded as a
    // pointer: the integer, which holds a word address.
    let forwarded = "define void @entry(ptr %rec, ptr %table) {
  %w = load i16, ptr %table
  store i16 %w, ptr %rec
  %p = inttoptr i16 %w to ptr
  store i16 0, ptr %p
  ret void
}
";
    let err = compile("integer_to_pointer", forwarded, &["--root", "entry"]).unwrap_err();
    assert!(err.contains("becomes a pointer"), "{err}");
    // `at` of the word: the pointer register takes the word.
    let at = "declare i16 @llvm.fshl.i16(i16, i16, i16)
define void @entry(ptr %rec) {
  %w = load i16, ptr %rec
  %b = call i16 @llvm.fshl.i16(i16 %w, i16 %w, i16 1)
  %p = inttoptr i16 %b to ptr
  store i16 0, ptr %p
  ret void
}
";
    let out = compile("integer_to_pointer", at, &["--root", "entry"]).unwrap();
    assert!(!out.asm.contains("shift"), "{}", out.asm);
}

#[test]
fn byte_copies() {
    // A count of whole words under an even mask: a word copy.
    let masked = "declare void @llvm.memcpy.p0.p0.i16(ptr, ptr, i16, i1)
define void @entry(ptr align 2 %d, ptr align 2 %s, i16 %n) {
  %b = shl i16 %n, 1
  %c = and i16 %b, 510
  call void @llvm.memcpy.p0.p0.i16(ptr align 2 %d, ptr align 2 %s, i16 %c, i1 false)
  ret void
}
";
    let out = compile("byte_copies", masked, &["--root", "entry"]).unwrap();
    assert!(!out.asm.contains("memcpy"), "{}", out.asm);
    // An odd count to pointers from the caller: the runtime's byte copy
    // would reach words below 0x8000 only.
    let odd = "declare void @llvm.memcpy.p0.p0.i16(ptr, ptr, i16, i1)
define void @entry(ptr %d, ptr %s) {
  call void @llvm.memcpy.p0.p0.i16(ptr %d, ptr %s, i16 7, i1 false)
  ret void
}
";
    let err = compile("byte_copies", odd, &["--root", "entry"]).unwrap_err();
    assert!(err.contains("byte by byte"), "{err}");
}

#[test]
fn byte_addresses() {
    // A record that data memory points to, walked by an even byte index
    // and compared with an end: word steps and a word compare, which hold
    // at 0x8000 and above.
    let words = "declare ptr @__carmel_ptr(i16)
define i16 @entry(ptr align 2 %rec) {
start:
  %w = load i16, ptr %rec, align 2
  %base = call ptr @__carmel_ptr(i16 %w)
  %end = getelementptr i8, ptr %base, i16 40
  br label %loop
loop:
  %i = phi i16 [ 4, %start ], [ %next, %loop ]
  %sum = phi i16 [ 0, %start ], [ %s, %loop ]
  %p = getelementptr inbounds i8, ptr %base, i16 %i
  %x = load i16, ptr %p, align 2
  %s = add i16 %sum, %x
  %next = add i16 %i, 8
  %q = getelementptr i8, ptr %base, i16 %next
  %more = icmp ult ptr %q, %end
  br i1 %more, label %loop, label %done
done:
  ret i16 %s
}
";
    let out = compile("byte_addresses", words, &["--root", "entry"]).unwrap();
    assert!(!out.asm.contains(",15"), "{}", out.asm);
    // An odd byte index, an ordered compare, and a byte access of the
    // caller's pointers, which may lie at 0x8000 or above.
    for (body, what) in [
        (
            "%p = getelementptr i8, ptr %a, i16 %n\n  %x = load i16, ptr %p, align 2\n  ret i16 %x",
            "may be odd",
        ),
        (
            "%c = icmp ult ptr %a, %b\n  %x = zext i1 %c to i16\n  ret i16 %x",
            "ordered pointer compare",
        ),
        (
            "%v = load i8, ptr %a\n  %x = zext i8 %v to i16\n  ret i16 %x",
            "half of the word is unknown",
        ),
    ] {
        let ir = format!("define i16 @entry(ptr %a, ptr %b, i16 %n) {{\n  {body}\n}}\n");
        let err = compile("byte_addresses", &ir, &["--root", "entry"]).unwrap_err();
        assert!(err.contains(what), "{err}");
    }
}
