#[macro_export]
macro_rules! git_revision {
    () => {
        match std::option_env!("GIT_REVISION") {
            Some(rev) => rev,
            None => $crate::git_version::git_version!(fallback = "<unknown>"),
        }
    };
}

#[macro_export]
macro_rules! version {
    () => {
        format!(
            "v{} git={}",
            clap::crate_version!(),
            $crate::git_revision!(),
        )
    };
}
