use std::error::Error;
use std::io::{Cursor, Write};

use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

use super::*;

fn skill_md(name: &str, version: &str) -> String {
    format!("---\nname: {name}\ndescription: test skill\nversion: {version}\n---\nbody\n")
}

fn zip_bytes(entries: &[(&str, &str)]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, contents) in entries {
            writer.start_file(*name, options)?;
            writer.write_all(contents.as_bytes())?;
        }
        writer.finish()?;
    }
    Ok(cursor.into_inner())
}

fn market_opts(version: &str) -> InstallOptions {
    InstallOptions {
        slug: Some("demo".to_string()),
        version: Some(version.to_string()),
        dir_name: None,
        display_name: Some("Demo Skill".to_string()),
        source: SkillSource::Market,
        force: false,
    }
}

fn install_demo(
    cwd: &Path,
    home: &Path,
    version: &str,
    force: bool,
) -> Result<InstallOutcome, Box<dyn Error>> {
    let bytes = zip_bytes(&[
        ("demo/SKILL.md", &skill_md("demo-skill", version)),
        ("demo/scripts/run.sh", "echo hi"),
    ])?;
    let mut opts = market_opts(version);
    opts.force = force;
    Ok(install_archive(
        cwd,
        home,
        SkillRoot::Agents,
        &opts,
        &bytes,
    )?)
}

#[test]
fn install_market_skill_writes_origin_and_scans() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let home = TempDir::new()?;
    let outcome = install_demo(temp.path(), home.path(), "1.2.3", false)?;

    assert!(outcome.ok);
    assert_eq!(outcome.dir_name, "demo");
    assert_eq!(outcome.root, "agents");
    assert_eq!(outcome.version.as_deref(), Some("1.2.3"));
    assert!(temp.path().join(".agents/skills/demo/SKILL.md").is_file());
    assert!(temp
        .path()
        .join(".agents/skills/demo/scripts/run.sh")
        .is_file());

    let origin = read_origin_json(&temp.path().join(".agents/skills/demo"));
    let Some(origin) = origin else {
        return Err("origin.json missing".into());
    };
    assert_eq!(origin.source.as_deref(), Some("market"));
    assert_eq!(origin.origin_type.as_deref(), Some("gildata-official"));
    assert_eq!(origin.installed_version.as_deref(), Some("1.2.3"));
    assert_eq!(origin.slug.as_deref(), Some("demo"));

    let items = scan_local_skills(temp.path(), home.path(), None)?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "demo-skill");
    assert_eq!(items[0].version.as_deref(), Some("1.2.3"));
    assert_eq!(items[0].origin_type, "gildata-official");
    assert_eq!(
        items[0]
            .origin
            .as_ref()
            .and_then(|origin| origin.slug.as_deref()),
        Some("demo")
    );
    Ok(())
}

#[test]
fn install_wqcode_root_writes_project_dot_dir() -> Result<(), Box<dyn Error>> {
    // SAFETY: 单测串行清 env，保证缺省 `.wqcode` 口径。
    unsafe { std::env::remove_var(crate::infra::config::PROJECT_DOT_DIR_ENV) };
    let want_dir = crate::infra::config::project_dot_dir();
    let want_id = crate::infra::config::project_dot_dir_id();
    let temp = TempDir::new()?;
    let home = TempDir::new()?;
    let bytes = zip_bytes(&[("demo/SKILL.md", &skill_md("demo-skill", "1.0.0"))])?;
    let opts = market_opts("1.0.0");
    let outcome = install_archive(temp.path(), home.path(), SkillRoot::Wqcode, &opts, &bytes)?;
    assert!(outcome.ok);
    assert_eq!(outcome.root, want_id);
    assert!(temp
        .path()
        .join(format!("{want_dir}/skills/demo/SKILL.md"))
        .is_file());
    let items = scan_local_skills(temp.path(), home.path(), None)?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].root, want_id);
    Ok(())
}

#[test]
fn skill_root_parse_only_accepts_project_dot_id() -> Result<(), Box<dyn Error>> {
    // SAFETY: 单测串行清 env，保证缺省口径。
    unsafe { std::env::remove_var(crate::infra::config::PROJECT_DOT_DIR_ENV) };
    let want_id = crate::infra::config::project_dot_dir_id();
    assert_eq!(SkillRoot::parse(Some(want_id.as_str()))?, SkillRoot::Wqcode);
    assert_eq!(SkillRoot::parse(None)?, SkillRoot::Global);
    assert_eq!(SkillRoot::parse(Some(""))?, SkillRoot::Global);
    assert_eq!(SkillRoot::parse(Some("global"))?, SkillRoot::Global);
    assert_eq!(SkillRoot::parse(Some("agents"))?, SkillRoot::Agents);
    assert!(SkillRoot::parse(Some("codex")).is_err());
    Ok(())
}

#[test]
fn install_accepts_unquoted_colon_description() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let home = TempDir::new()?;
    let body =
        "---\nname: demo-skill\ndescription: Build for AWS: ECS\nversion: 1.0.0\n---\nbody\n";
    let bytes = zip_bytes(&[("demo/SKILL.md", body)])?;
    let opts = market_opts("1.0.0");
    install_archive(temp.path(), home.path(), SkillRoot::Agents, &opts, &bytes)?;
    let items = scan_local_skills(temp.path(), home.path(), None)?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].description, "Build for AWS: ECS");
    Ok(())
}

#[test]
fn install_rejects_zip_slip() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let home = TempDir::new()?;
    let bytes = zip_bytes(&[("../evil.txt", "x")])?;
    let opts = market_opts("1.0.0");
    match install_archive(temp.path(), home.path(), SkillRoot::Agents, &opts, &bytes) {
        Err(SkillError::BadRequest(_)) => Ok(()),
        Ok(_) => Err("zip-slip was accepted".into()),
        Err(other) => Err(format!("unexpected error: {other}").into()),
    }
}

#[test]
fn install_requires_existing_dir_unless_forced() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let home = TempDir::new()?;
    install_demo(temp.path(), home.path(), "1.0.0", false)?;
    let bytes = zip_bytes(&[("demo/SKILL.md", &skill_md("demo-skill", "2.0.0"))])?;
    let opts = market_opts("2.0.0");
    match install_archive(temp.path(), home.path(), SkillRoot::Agents, &opts, &bytes) {
        Err(SkillError::Conflict(_)) => {}
        other => return Err(format!("expected conflict, got {other:?}").into()),
    }
    let mut forced = market_opts("2.0.0");
    forced.force = true;
    install_archive(temp.path(), home.path(), SkillRoot::Agents, &forced, &bytes)?;
    let items = scan_local_skills(temp.path(), home.path(), None)?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].version.as_deref(), Some("2.0.0"));
    assert!(!temp
        .path()
        .join(".agents/skills/demo/scripts/run.sh")
        .exists());
    Ok(())
}

#[test]
fn global_scan_keeps_skill_with_same_name_in_workspace() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let home = TempDir::new()?;
    let workspace = temp.path().join(".agents/skills/local");
    let global = home.path().join("skills/installed");
    for path in [&workspace, &global] {
        fs::create_dir_all(path)?;
        fs::write(path.join(SKILL_MD), skill_md("demo-skill", "1.0.0"))?;
    }

    let all = scan_local_skills(temp.path(), home.path(), None)?;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].root, "agents");

    let global_only = scan_local_skills(temp.path(), home.path(), Some(SkillRoot::Global))?;
    assert_eq!(global_only.len(), 1);
    assert_eq!(global_only[0].dir_name, "installed");
    Ok(())
}

#[test]
fn install_renames_lowercase_skill_marker() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let home = TempDir::new()?;
    let bytes = zip_bytes(&[("demo/skill.md", &skill_md("demo-skill", "1.0.0"))])?;
    let opts = market_opts("1.0.0");
    install_archive(temp.path(), home.path(), SkillRoot::Agents, &opts, &bytes)?;
    assert!(temp.path().join(".agents/skills/demo/SKILL.md").is_file());
    Ok(())
}

#[test]
fn uninstall_removes_skill_and_rejects_traversal() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let home = TempDir::new()?;
    install_demo(temp.path(), home.path(), "1.0.0", false)?;
    let dir = temp.path().join(".agents/skills/demo");
    assert!(dir.is_dir());
    uninstall_skill_dir(temp.path(), home.path(), SkillRoot::Agents, "demo")?;
    assert!(!dir.exists());

    install_demo(temp.path(), home.path(), "1.0.0", false)?;
    match uninstall_skill_dir(temp.path(), home.path(), SkillRoot::Agents, "../demo") {
        Err(SkillError::BadRequest(_)) => Ok(()),
        other => Err(format!("expected bad request, got {other:?}").into()),
    }
}

#[test]
fn global_root_ignores_cwd_for_install_scan_and_uninstall() -> Result<(), Box<dyn Error>> {
    // 技能广场不再依赖工具区：`root=global` 时 cwd 可缺省（空路径）也不影响落盘/扫描/卸载。
    let home = TempDir::new()?;
    let bytes = zip_bytes(&[("demo/SKILL.md", &skill_md("demo-skill", "9.9.9"))])?;
    let outcome = install_archive(
        Path::new(""),
        home.path(),
        SkillRoot::Global,
        &market_opts("9.9.9"),
        &bytes,
    )?;
    assert!(outcome.ok);
    assert_eq!(outcome.root, "global");
    let target = home.path().join("skills").join("demo");
    assert!(target.join(SKILL_MD).is_file());

    let items = scan_local_skills(Path::new(""), home.path(), Some(SkillRoot::Global))?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].root, "global");
    assert_eq!(items[0].dir_name, "demo");
    assert_eq!(items[0].skill_path, target.join(SKILL_MD).to_string_lossy());

    // 传一个不存在的绝对 cwd 也必须得到同一份全局列表（工作区被删不误伤广场）。
    let other = scan_local_skills(
        Path::new("Z:/not-a-workspace"),
        home.path(),
        Some(SkillRoot::Global),
    )?;
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].skill_path, items[0].skill_path);

    uninstall_skill_dir(Path::new(""), home.path(), SkillRoot::Global, "demo")?;
    assert!(!target.exists());
    Ok(())
}

#[test]
fn only_global_root_skips_workspace_cwd() {
    assert!(!requires_workspace_cwd(Some(SkillRoot::Global)));
    assert!(requires_workspace_cwd(Some(SkillRoot::Agents)));
    assert!(requires_workspace_cwd(Some(SkillRoot::Wqcode)));
    // 不带 root = 合并扫描全局+工作区，仍必须有工作区。
    assert!(requires_workspace_cwd(None));
    // 安装/卸载/开目录的缺省根就是全局。
    assert_eq!(SkillRoot::parse(None).ok(), Some(SkillRoot::Global));
}

#[tokio::test]
async fn resolve_skill_cwd_relaxes_only_global_root() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let workspace = TempDir::new()?;
    let data_file = home.path().join("web-workspaces.json");
    fs::write(
        &data_file,
        format!(
            "[{{\"id\":\"w1\",\"name\":\"ws\",\"cwd\":{}}}]",
            serde_json::to_string(&workspace.path().to_string_lossy().to_string())?
        ),
    )?;
    let store = WorkspaceStore::new(data_file);

    // 全局根：cwd 缺省 → 空路径（Global 分支不使用 cwd），不报错。
    let resolved = resolve_skill_cwd(&store, None, Some(SkillRoot::Global)).await?;
    assert_eq!(resolved, PathBuf::new());
    // 全局根：cwd 对不上已登记工作区（工作区被删/端口变了）也不 4xx。
    let resolved = resolve_skill_cwd(&store, Some("Z:/gone"), Some(SkillRoot::Global)).await?;
    assert_eq!(resolved, PathBuf::new());
    // 全局根：cwd 是已登记工作区则原样透传，供 skills/list 之类旁路使用。
    let registered = workspace.path().to_string_lossy().to_string();
    let resolved = resolve_skill_cwd(&store, Some(&registered), Some(SkillRoot::Global)).await?;
    assert_eq!(resolved, workspace.path());

    // 工作区根 / 不带 root 的合并扫描：cwd 必填且必须已登记。
    for root in [None, Some(SkillRoot::Agents), Some(SkillRoot::Wqcode)] {
        match resolve_skill_cwd(&store, None, root).await {
            Err(SkillError::BadRequest(_)) => {}
            other => return Err(format!("expected bad request for {root:?}, got {other:?}").into()),
        }
        match resolve_skill_cwd(&store, Some("Z:/gone"), root).await {
            Err(SkillError::Forbidden(_)) => {}
            other => return Err(format!("expected forbidden for {root:?}, got {other:?}").into()),
        }
    }
    Ok(())
}
