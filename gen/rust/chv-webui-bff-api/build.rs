fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proto_dir =
        std::path::PathBuf::from(std::env!("CARGO_MANIFEST_DIR")).join("../../../proto");
    let protos = [
        proto_dir.join("webui/webui-bff.proto"),
        proto_dir.join("webui/webui-tasks.proto"),
        proto_dir.join("webui/webui-viewmodels.proto"),
    ];

    // `tonic_prost_build` does not emit rerun directives itself, so without
    // these a cached build script keeps serving code generated from an older
    // protocol after a `.proto` edit. That is especially easy to hit in CI,
    // where `target/` is restored from a cache keyed on `Cargo.lock`, and on
    // the KVM qualification runner, which reuses `CHV_QUAL_ROOT/target`
    // across runs.
    for proto in &protos {
        println!("cargo:rerun-if-changed={}", proto.display());
    }

    tonic_prost_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_protos(&protos, &[proto_dir])
        .map_err(|error| format!("failed to compile protos: {error}"))?;
    Ok(())
}
