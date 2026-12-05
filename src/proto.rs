pub mod mozc {
    include!(concat!(env!("OUT_DIR"), "/mozc.rs"));

    pub mod ipc {
        include!(concat!(env!("OUT_DIR"), "/mozc.ipc.rs"));
    }

    pub mod config {
        include!(concat!(env!("OUT_DIR"), "/mozc.config.rs"));
    }

    pub mod commands {
        include!(concat!(env!("OUT_DIR"), "/mozc.commands.rs"));
    }
}
