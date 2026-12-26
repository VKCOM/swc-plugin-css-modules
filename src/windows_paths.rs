use std::{
    borrow::Cow,
    io,
    path::{Path, PathBuf},
};

use path_absolutize::Absolutize;

/// Splits a slash-normalized absolute Windows path, including its WASI form.
pub(crate) fn volume(path: &str) -> Option<(&str, &str)> {
    let disk_path = path.strip_prefix('/').unwrap_or(path);
    if matches!(disk_path.as_bytes(), [letter, b':', b'/', ..] if letter.is_ascii_alphabetic()) {
        return Some(disk_path.split_at(2));
    }

    let (server, rest) = path.strip_prefix("//")?.split_once('/')?;
    let share = rest.split('/').next()?;
    if server.is_empty() || share.is_empty() || server == "?" || server == "." {
        return None;
    }

    Some(path.split_at(3 + server.len() + share.len()))
}

pub(crate) fn plugin_path(path: &str, base: &Path) -> PathBuf {
    let base_volume = base.to_str().and_then(volume).map(|(volume, _)| volume);
    let disk_path = path.strip_prefix('/').unwrap_or(path);
    let has_windows_prefix = path.starts_with(r"\\")
        || matches!(disk_path.as_bytes(), [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic());
    let path = if cfg!(windows) || base_volume.is_some() || has_windows_prefix {
        Cow::Owned(path.replace('\\', "/"))
    } else {
        Cow::Borrowed(path)
    };
    let path = match path.strip_prefix("//?/") {
        Some(verbatim)
            if verbatim
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("UNC/")) =>
        {
            Cow::Owned(format!("//{}", &verbatim[4..]))
        }
        Some(verbatim) if volume(verbatim).is_some() => Cow::Borrowed(verbatim),
        _ => Cow::Borrowed(path.as_ref()),
    };
    let path = path.as_ref();

    if let Some((volume, rest)) = volume(path).filter(|(volume, _)| !volume.starts_with("//")) {
        // WASI represents the drive as the first component of a Unix path.
        let root = if cfg!(windows) { "" } else { "/" };
        return PathBuf::from(format!("{root}{}{rest}", volume.to_ascii_uppercase()));
    }

    if path.starts_with("//") && cfg!(windows) {
        return PathBuf::from(path.replace('/', "\\"));
    }

    if path.starts_with('/') && !path.starts_with("//") {
        if cfg!(windows) {
            return base.join(path);
        }
        if let Some(volume) = base_volume {
            let root = if volume.starts_with("//") { "" } else { "/" };
            return PathBuf::from(format!("{root}{volume}{path}"));
        }
    }

    PathBuf::from(path)
}

pub(crate) fn absolutize(path: &Path, base: &Path) -> io::Result<PathBuf> {
    if !cfg!(windows) {
        let base_volume = base.to_str().and_then(volume);
        let path_volume = path.to_str().and_then(volume);
        let resolved_volume = if path.is_absolute() {
            path_volume
        } else {
            base_volume
        };
        if let Some((volume, _)) = resolved_volume {
            let base = base_volume.map_or("/", |(_, tail)| tail);
            let tail = path_volume.map_or(path, |(_, tail)| Path::new(tail));
            let base = if base.is_empty() { "/" } else { base };
            let tail = if path_volume.is_some() && tail.as_os_str().is_empty() {
                Path::new("/")
            } else {
                tail
            };
            let path = tail.absolutize_from(base)?;
            let root = if volume.starts_with("//") { "" } else { "/" };
            return Ok(PathBuf::from(format!("{root}{volume}{}", path.display())));
        }
    }

    path.absolutize_from(base).map(Cow::into_owned)
}

pub(crate) fn hash_path(path: &Path, base: &Path) -> String {
    let file = path.to_str().map(with_slashes);
    let context = base.to_str().map(with_slashes);
    let (path, base) = if let (Some((file_volume, tail)), Some((base_volume, base_tail))) = (
        file.as_deref().and_then(volume),
        context.as_deref().and_then(volume),
    ) {
        // Windows has no relative path between two volumes.
        if !file_volume.eq_ignore_ascii_case(base_volume)
            && file_volume.to_lowercase() != base_volume.to_lowercase()
        {
            return format!("{file_volume}{tail}");
        }
        // Exclude the volume so pathdiff cannot compare its spelling again.
        (
            Path::new(tail.trim_start_matches('/')),
            Path::new(base_tail.trim_start_matches('/')),
        )
    } else {
        (path, base)
    };

    pathdiff::diff_paths(path, base)
        .unwrap()
        .to_str()
        .unwrap()
        .replace('\\', "/")
}

fn with_slashes(path: &str) -> Cow<'_, str> {
    if cfg!(windows) && path.contains('\\') {
        Cow::Owned(path.replace('\\', "/"))
    } else {
        Cow::Borrowed(path)
    }
}
