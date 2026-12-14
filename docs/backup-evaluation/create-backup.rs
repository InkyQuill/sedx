use sedx::backup_manager::BackupManager;
use std::{env, path::PathBuf};

fn main() {
    let files: Vec<_> = env::args_os().skip(1).map(PathBuf::from).collect();
    let mut manager = BackupManager::new().expect("open benchmark store");
    println!(
        "{}",
        manager
            .create_backup("1s/^alpha/ALPHA/", &files)
            .expect("save backup")
    );
}
