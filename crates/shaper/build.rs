//! Builds HarfBuzz with counters on what each lookup costs.

use std::path::{Path, PathBuf};
use std::{env, fs};

const RECURSE: &str = "    bool ret = recurse_func (this, sub_lookup_index);";
const COUNTED_RECURSE: &str = "    int fm_before = buffer->max_ops, fm_saved = fm_child; fm_child = 0;
    bool ret = recurse_func (this, sub_lookup_index);
    {
      int spent = fm_before - buffer->max_ops + 1;
      fm_self[sub_lookup_index] += spent - fm_child;
      fm_calls[sub_lookup_index]++;
      fm_child = fm_saved + spent;
    }";

const START_PASS: &str = "	c.set_lookup_index (lookup_index);\n	c.set_lookup_mask (lookup.mask, false);";
const COUNTED_START_PASS: &str = "	int fm_before = buffer->max_ops; fm_child = 0;
	c.set_lookup_index (lookup_index);\n	c.set_lookup_mask (lookup.mask, false);";
const END_PASS: &str = "			     *accel);\n      }";
/// Positioning comes last, and all counts as one lookup.
const COUNTED_END_PASS: &str = "			     *accel);
	unsigned fm_index = Proxy::table_index ? 8191 : lookup_index;
	fm_self[fm_index] += fm_before - buffer->max_ops - fm_child;
	fm_calls[fm_index]++;\n      }";

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();

    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());

        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else if matches!(
            entry.path().extension().and_then(|ext| ext.to_str()),
            Some("hh" | "cc" | "h")
        ) {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn edit(file: PathBuf, from: &str, to: &str) {
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains(from), "{} is not as expected", file.display());

    fs::write(file, text.replacen(from, to, 1)).unwrap();
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=shim.cc");
    println!("cargo:rerun-if-env-changed=HARFBUZZ");

    // browsers do not all have the same version, so HARFBUZZ can be the path of another one
    let other = env::var_os("HARFBUZZ").map(PathBuf::from);
    let source = other
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("harfbuzz"))
        .join("src");
    assert!(
        source.join("harfbuzz.cc").exists(),
        "run `git submodule update --init --depth 1` first"
    );

    let copy = PathBuf::from(env::var("OUT_DIR").unwrap()).join("harfbuzz");
    copy_tree(&source, &copy);
    edit(copy.join("hb-ot-layout-gsubgpos.hh"), RECURSE, COUNTED_RECURSE);
    edit(copy.join("hb-ot-layout.cc"), START_PASS, COUNTED_START_PASS);
    edit(copy.join("hb-ot-layout.cc"), END_PASS, COUNTED_END_PASS);
    edit(
        copy.join("hb-buffer.cc"),
        "  }\n}\nvoid\nhb_buffer_t::leave ()",
        "  }\n  fm_start = max_ops;\n}\nvoid\nhb_buffer_t::leave ()",
    );
    edit(
        copy.join("hb-buffer.cc"),
        "  max_ops = HB_BUFFER_MAX_OPS_DEFAULT;\n",
        "  fm_left = max_ops;\n  max_ops = HB_BUFFER_MAX_OPS_DEFAULT;\n",
    );

    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .opt_level(2)
        .file("shim.cc")
        .include(&copy)
        .define("HB_NO_PRAGMA_GCC_DIAGNOSTIC_ERROR", None)
        .define("HAVE_PTHREAD", "1")
        .warnings(false)
        .compile("ferristype_harfbuzz");
}
