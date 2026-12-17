//! Conservative, row-aligned validation for independent extraction directories.
use serde::Deserialize;
use std::{
    fs, io,
    path::{Component, Path, PathBuf, Prefix},
};

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct BatchPathRow {
    pub input: String,
    pub output: String,
}

fn is_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}

fn clean_path(raw: &str, require_directory: bool) -> Result<PathBuf, String> {
    // Do not trim: Windows silently aliases trailing whitespace in a path.
    if raw != raw.trim() {
        return Err("目录首尾不能含空白字符".into());
    }
    if raw.is_empty() || raw.contains('\0') {
        return Err("请选择有效的绝对目录".into());
    }
    let path = Path::new(raw);
    // Reject device namespaces, drive-relative paths and UNC aliases with unusual prefixes.
    match path.components().next() {
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::UNC(_, _))
                && path.is_absolute() => {}
        _ => return Err("仅支持普通绝对磁盘路径或 UNC 路径".into()),
    }
    // Windows silently trims trailing dots/spaces and accepts reserved DOS names; never
    // compare two paths lexically before excluding these aliases and traversal syntax.
    let rest = if raw.starts_with("\\\\") {
        raw.trim_start_matches('\\')
            .splitn(3, '\\')
            .nth(2)
            .unwrap_or("")
    } else {
        raw.get(3..).unwrap_or("")
    };
    for part in rest.split(['\\', '/']) {
        if part.is_empty() {
            continue;
        }
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        if matches!(part, "." | "..")
            || part.ends_with([' ', '.'])
            || part.contains(':')
            || matches!(
                stem.as_str(),
                "CON"
                    | "PRN"
                    | "AUX"
                    | "NUL"
                    | "COM1"
                    | "COM2"
                    | "COM3"
                    | "COM4"
                    | "COM5"
                    | "COM6"
                    | "COM7"
                    | "COM8"
                    | "COM9"
                    | "LPT1"
                    | "LPT2"
                    | "LPT3"
                    | "LPT4"
                    | "LPT5"
                    | "LPT6"
                    | "LPT7"
                    | "LPT8"
                    | "LPT9"
            )
        {
            return Err("目录包含别名、保留名称或不安全路径段".into());
        }
    }
    let mut missing = Vec::new();
    let mut ancestor = path;
    let existing = loop {
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if is_reparse(&meta) {
                    return Err("目录含链接或重解析点".into());
                }
                if !meta.is_dir() {
                    return Err("目录或父级不是文件夹".into());
                }
                break ancestor;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(ancestor.file_name().ok_or("无法解析目录")?.to_os_string());
                ancestor = ancestor.parent().ok_or("无法解析目录")?;
            }
            Err(error) => return Err(format!("无法检查目录: {error}")),
        }
    };
    if require_directory && !missing.is_empty() {
        return Err("输入目录不存在".into());
    }
    for parent in existing.ancestors() {
        if parent.as_os_str().is_empty() {
            continue;
        }
        let meta =
            fs::symlink_metadata(parent).map_err(|error| format!("无法检查父目录: {error}"))?;
        if is_reparse(&meta) {
            return Err("目录含链接或重解析点".into());
        }
    }
    let mut resolved =
        fs::canonicalize(existing).map_err(|error| format!("无法解析目录: {error}"))?;
    for segment in missing.into_iter().rev() {
        resolved.push(segment);
    }
    if resolved.parent().is_none()
        || resolved
            .parent()
            .is_some_and(|parent| parent.as_os_str().is_empty())
    {
        return Err("不可直接使用磁盘根目录".into());
    }
    Ok(resolved)
}

fn key(path: &Path) -> String {
    let path = path.to_string_lossy().replace('/', "\\");
    path.trim_end_matches('\\').to_lowercase()
}
fn contains(parent: &str, child: &str) -> bool {
    parent == child
        || child
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('\\'))
}
fn overlap(left: &str, right: &str) -> bool {
    contains(left, right) || contains(right, left)
}
pub(crate) fn overlaps_protected(rows: &[BatchPathRow], journal: &Path) -> bool {
    let journal = key(journal);
    rows.iter().any(|row| {
        [row.input.as_str(), row.output.as_str()]
            .iter()
            .any(|raw| clean_path(raw, false).is_ok_and(|path| overlap(&key(&path), &journal)))
    })
}
fn error_at(errors: &mut [String], index: usize, message: &str) {
    if !errors[index].is_empty() {
        errors[index].push_str("；");
    }
    errors[index].push_str(message);
}

/// Returns one error per row; an empty error means the row passed every preflight check.
/// `protected_root` is the application workspace root (including all internal state).
pub(crate) fn validate(
    rows: Vec<BatchPathRow>,
    protected_root: Option<&Path>,
    moving: bool,
) -> Vec<String> {
    let mut errors = vec![String::new(); rows.len()];
    let mut inputs = vec![None; rows.len()];
    let mut outputs = vec![None; rows.len()];
    let protected = protected_root
        .and_then(|root| clean_path(&root.to_string_lossy(), false).ok())
        .map(|root| key(&root));
    let critical: Vec<String> = protected_root
        .into_iter()
        .flat_map(|root| {
            let common = [
                "data",
                ".work",
                "runtime",
                "release",
                "target",
                "apps",
                "crates",
                "third_party",
                "dist",
            ];
            let move_only = ["workspace", "packages", ".dsh-meow"];
            common
                .into_iter()
                .chain(move_only.into_iter().filter(move |_| moving))
                .filter_map(move |name| {
                    clean_path(&root.join(name).to_string_lossy(), false)
                        .ok()
                        .map(|path| key(&path))
                })
        })
        .collect();
    for (index, row) in rows.iter().enumerate() {
        match clean_path(&row.input, true) {
            Ok(path) => inputs[index] = Some(key(&path)),
            Err(message) => error_at(&mut errors, index, &format!("输入: {message}")),
        }
        match clean_path(&row.output, false) {
            Ok(path) => outputs[index] = Some(key(&path)),
            Err(message) => error_at(&mut errors, index, &format!("输出: {message}")),
        }
        if let (Some(input), Some(output)) = (&inputs[index], &outputs[index]) {
            if (moving && overlap(input, output))
                || (!moving && contains(output, input) && output != input)
            {
                error_at(&mut errors, index, "输入与输出目录不可相互嵌套");
            }
        }
        if let Some(protected) = protected.as_ref() {
            if inputs[index]
                .as_ref()
                .is_some_and(|input| contains(input, protected))
                || outputs[index]
                    .as_ref()
                    .is_some_and(|output| contains(output, protected))
                || [&inputs[index], &outputs[index]]
                    .into_iter()
                    .flatten()
                    .any(|path| critical.iter().any(|sensitive| contains(sensitive, path)))
            {
                error_at(&mut errors, index, "不能使用程序根目录、关键目录及其父目录");
            }
        }
    }
    for i in 0..rows.len() {
        for j in (i + 1)..rows.len() {
            if let (Some(a), Some(b)) = (&inputs[i], &inputs[j]) {
                if overlap(a, b) {
                    error_at(&mut errors, i, "输入目录与其他任务重复或嵌套");
                    error_at(&mut errors, j, "输入目录与其他任务重复或嵌套");
                }
            }
            if let (Some(a), Some(b)) = (&outputs[i], &inputs[j]) {
                if overlap(a, b) {
                    error_at(&mut errors, i, "输出目录与其他任务的输入目录交叉");
                    error_at(&mut errors, j, "输入目录与其他任务的输出目录交叉");
                }
            }
            if let (Some(a), Some(b)) = (&outputs[j], &inputs[i]) {
                if overlap(a, b) {
                    error_at(&mut errors, j, "输出目录与其他任务的输入目录交叉");
                    error_at(&mut errors, i, "输入目录与其他任务的输出目录交叉");
                }
            }
            // Shared output roots are valid: extraction's destination conflict
            // policy handles independent files. Nested but unequal outputs are not.
            if let (Some(a), Some(b)) = (&outputs[i], &outputs[j]) {
                if a != b && overlap(a, b) {
                    error_at(&mut errors, i, "输出目录与其他任务的输出目录嵌套");
                    error_at(&mut errors, j, "输出目录与其他任务的输出目录嵌套");
                }
            }
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(input: &Path, output: &Path) -> BatchPathRow {
        BatchPathRow {
            input: input.display().to_string(),
            output: output.display().to_string(),
        }
    }
    #[test]
    fn catches_nested_inputs_cross_outputs_and_allows_shared_destinations() {
        let root = std::env::temp_dir().join(format!("qe-paths-{}", std::process::id()));
        let a = root.join("a");
        let b = root.join("b");
        fs::create_dir_all(a.join("child")).unwrap();
        fs::create_dir_all(&b).unwrap();
        let out = root.join("out");
        assert_eq!(
            validate(vec![row(&a, &out), row(&b, &out)], None, false),
            vec!["", ""]
        );
        assert!(validate(vec![row(&a, &out), row(&a, &out)], None, false)
            .iter()
            .all(|e| !e.is_empty()));
        assert!(validate(vec![row(&a, &b), row(&b, &out)], None, false)
            .iter()
            .all(|e| !e.is_empty()));
        assert!(validate(
            vec![row(&a, &out), row(&a.join("child"), &out)],
            None,
            false
        )
        .iter()
        .all(|e| !e.is_empty()));
        assert_eq!(
            validate(vec![row(&a, &a.join("new-child"))], None, false),
            vec![""]
        );
        assert!(!validate(vec![row(&a, &a.join("new-child"))], None, true)[0].is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn rejects_aliases_and_protected_root() {
        let root = std::env::temp_dir().join(format!("qe-path-guard-{}", std::process::id()));
        let input = root.join("input");
        fs::create_dir_all(&input).unwrap();
        assert_eq!(
            validate(vec![row(&input, &root.join("other"))], Some(&root), false),
            vec![""]
        );
        assert!(!validate(vec![row(&root, &root.join("other"))], Some(&root), false)[0].is_empty());
        assert!(!validate(vec![row(&input, &root.join("data"))], Some(&root), false)[0].is_empty());
        assert!(!validate(
            vec![row(&input, &root.join("workspace"))],
            Some(&root),
            true
        )[0]
        .is_empty());
        assert!(!validate(
            vec![BatchPathRow {
                input: input.display().to_string(),
                output: format!("{}\\unsafe.\\out", root.display())
            }],
            None,
            false
        )[0]
        .is_empty());
        assert!(!validate(
            vec![BatchPathRow {
                input: input.display().to_string(),
                output: "relative".into()
            }],
            None,
            false
        )[0]
        .is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}
