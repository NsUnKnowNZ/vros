//! Tells the compiler's cfg check that `target_os = "vros"` is a value
//! this crate means (the development machine's compiler does not know
//! VROS).

fn main() {
    println!("cargo::rustc-check-cfg=cfg(target_os, values(\"vros\"))");
}
