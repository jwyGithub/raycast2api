use super::startup::non_empty;
use super::*;

/// 用一组变量代替进程环境;没有列出的变量视为未设置。
fn env<'a>(
    pairs: &'a [(&'a str, &'a str)],
) -> impl Fn(&str) -> Result<Option<String>, String> + 'a {
    move |name| {
        Ok(non_empty(
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned()),
        ))
    }
}

#[test]
fn one_pass_over_the_environment_yields_both_configurations() {
    // A console password requires a session secret of at least 32 bytes.
    let pairs = [
        ("PORT", "9000"),
        ("DASHBOARD_PASSWORD", "pw"),
        (
            "DASHBOARD_SESSION_SECRET",
            "ssssssssssssssssssssssssssssssss",
        ),
    ];
    // Every variable the gateway knows about is read exactly once, however
    // many configuration values are built from it.
    let reads = std::cell::RefCell::new(Vec::new());
    let read = |name: &str| {
        reads.borrow_mut().push(name.to_owned());
        Ok(pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned()))
    };
    let (startup, runtime) = from_env_with(&read).unwrap();
    assert_eq!(startup.bind_addr.port(), 9000);
    assert_eq!(runtime.dashboard_password.as_deref(), Some("pw"));
    let mut reads = reads.into_inner();
    let total = reads.len();
    reads.sort_unstable();
    reads.dedup();
    assert_eq!(
        total,
        reads.len(),
        "the environment was read more than once for one variable: {reads:?}"
    );
}

#[test]
fn an_invalid_console_password_setting_stops_startup() {
    // The listen address is valid here; it is the credentials that are not.
    let error = from_env_with(&env(&[("DASHBOARD_PASSWORD", "pw")])).unwrap_err();
    assert!(error.contains("DASHBOARD_SESSION_SECRET"), "{error}");
}

#[test]
fn a_variable_that_cannot_be_read_stops_startup_with_its_own_error() {
    let error = from_env_with(&|_| Err("boom".to_owned())).unwrap_err();
    assert_eq!(error, "boom");
}
