// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! POSIX path helpers for the remote side (port of `RemotePath` in `RemoteModels.swift`).

pub fn join(base: &str, name: &str) -> String {
    if base == "/" {
        format!("/{name}")
    } else if base.ends_with('/') {
        format!("{base}{name}")
    } else {
        format!("{base}/{name}")
    }
}

pub fn resolve(path: &str, relative_to: &str) -> String {
    let absolute = if path.starts_with('/') { path.to_string() } else { join(relative_to, path) };
    let mut components: Vec<&str> = Vec::new();
    for component in absolute.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop();
            }
            other => components.push(other),
        }
    }
    format!("/{}", components.join("/"))
}

pub fn parent(path: &str) -> String {
    if path == "/" || path.is_empty() {
        return "/".into();
    }
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    match trimmed.rfind('/') {
        None | Some(0) => "/".into(),
        Some(index) => trimmed[..index].to_string(),
    }
}

pub fn name(path: &str) -> String {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_remote_paths() {
        assert_eq!(resolve("../x/./y", "/home/test"), "/home/x/y");
        assert_eq!(resolve("/../..", "/home"), "/");
        assert_eq!(parent("/home/test/"), "/home");
        assert_eq!(parent("/home"), "/");
        assert_eq!(parent("/"), "/");
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/a/", "b"), "/a/b");
        assert_eq!(name("/a/b/"), "b");
    }
}
