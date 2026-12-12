fn main() {
    println!(
        "cargo:rustc-env=DRCOM_BUILD_TARGET={}",
        std::env::var("TARGET").unwrap()
    );
}
