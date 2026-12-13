use std::{env, fs, path::PathBuf};

fn main() {
    let path = "../../src/eva_companion.rs";
    println!("cargo:rerun-if-changed={path}");
    let source = fs::read_to_string(path).unwrap();
    let mut code = String::from("use companion_protocol::{self as host, Rect};\n");
    // Both selectors are top-level functions in the GTK owner. Keep their
    // real bodies together so the fixture exercises the same placement rules.
    for name in ["safe_edge", "safe_size"] {
        let start = source.find(&format!("\nfn {name}(")).expect(name);
        let end = source[start..].find("\n}").expect(name) + 2;
        code.push_str(&source[start..start + end]);
    }
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("geometry.rs"),
        code,
    )
    .unwrap();
}
