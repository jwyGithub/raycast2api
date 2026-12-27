use super::*;

fn startup(accounts_db: &str) -> StartupConfig {
    StartupConfig {
        accounts_db: accounts_db.to_owned(),
        ..StartupConfig::default()
    }
}

#[test]
fn vision_images_live_next_to_the_database_file() {
    let dir = vision_dir(&startup("store/store.db"));
    assert_eq!(dir, Path::new("store").join("vision"));
    let dir = vision_dir(&startup("/var/lib/raycast2api/data/store.db"));
    assert_eq!(dir, Path::new("/var/lib/raycast2api/data").join("vision"));
}

#[test]
fn a_bare_database_file_gets_a_vision_directory_in_the_working_directory() {
    // `store.db` has no directory part: `parent()` is an empty path, which
    // must not turn into an absolute `/vision`.
    assert_eq!(vision_dir(&startup("store.db")), PathBuf::from("vision"));
    // The in-memory database used by tests has no useful location either.
    assert_eq!(vision_dir(&startup(":memory:")), PathBuf::from("vision"));
}
