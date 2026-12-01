fn main() {
    println!("cargo:rustc-link-arg-cdylib=/DELAYLOAD:svi-probe-delayed.dll");
    println!("cargo:rustc-link-lib=delayimp");
}
