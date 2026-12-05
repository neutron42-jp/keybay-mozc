fn main() {
    println!("cargo:rerun-if-changed=proto/ipc/ipc.proto");
    println!("cargo:rerun-if-changed=proto/protocol/commands.proto");
    println!("cargo:rerun-if-changed=proto/protocol/candidate_window.proto");
    println!("cargo:rerun-if-changed=proto/protocol/config.proto");
    println!("cargo:rerun-if-changed=proto/protocol/engine_builder.proto");

    prost_build::compile_protos(
        &["proto/ipc/ipc.proto", "proto/protocol/commands.proto"],
        &["proto"],
    )
    .expect("failed to compile mozc protobufs");
}
