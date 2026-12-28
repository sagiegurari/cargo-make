use fsio::path::{canonicalize_as_string, get_temporary_file_path};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_load_directories(output: Output, cwd: &str, workspace: &str) {
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for (key, value) in [("test-current", cwd), ("test-workspace", workspace)] {
        let prefix = format!("{key}=");
        assert_eq!(
            stdout
                .lines()
                .find_map(|line| line.trim().strip_prefix(&prefix)),
            Some(value),
            "{stdout}"
        );
    }
}

#[test]
fn inherited_load_script_reports_workspace_root_and_member_directory() {
    let workspace = Workspace(PathBuf::from(get_temporary_file_path("workspace")));
    let member = workspace.0.join("crates").join("member");
    fs::create_dir_all(member.join("src")).unwrap();
    fs::write(member.join("src/lib.rs"), "").unwrap();
    fs::write(
        workspace.0.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/member\"]\n",
    )
    .unwrap();
    fs::write(
        member.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        workspace.0.join("Makefile.toml"),
        r#"[config]
skip_git_env_info = true
skip_rust_env_info = true
load_script = '''
#!@duckscript
workspace = get_env CARGO_MAKE_WORKSPACE_WORKING_DIRECTORY
current = get_env CARGO_MAKE_WORKING_DIRECTORY
echo "test-workspace=${workspace}"
echo "test-current=${current}"
'''
[tasks.verify]
workspace = false
script = '''
#!@duckscript
echo done
'''
"#,
    )
    .unwrap();
    fs::write(
        member.join("Makefile.toml"),
        "extend = \"../../Makefile.toml\"\n",
    )
    .unwrap();

    let expected_workspace = canonicalize_as_string(&workspace.0).unwrap();
    let inherited_root = canonicalize_as_string(&workspace.0.parent().unwrap()).unwrap();
    for (cwd, inherited_workspace) in [
        (&workspace.0, None),
        (&member, None),
        (&member, Some(inherited_root.as_str())),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-make"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("CARGO_MAKE_") {
                command.env_remove(key);
            }
        }
        if let Some(workspace) = inherited_workspace {
            command.env("CARGO_MAKE_WORKSPACE_WORKING_DIRECTORY", workspace);
        }
        let output = command
            .args([
                "make",
                "--disable-check-for-updates",
                "--no-color",
                "verify",
            ])
            .env("CARGO_NET_OFFLINE", "true")
            .current_dir(cwd)
            .output()
            .unwrap();
        assert_load_directories(
            output,
            &canonicalize_as_string(cwd).unwrap(),
            inherited_workspace.unwrap_or(&expected_workspace),
        );
    }
}
