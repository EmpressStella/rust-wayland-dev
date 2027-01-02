use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use genoa_settings::secure_storage::write_private_string;

fn render(home: &Path) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_genoa-settings"))
        .arg("--render-managed-config")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .output()
}

#[test]
fn drawer_error_keeps_the_previous_fragment() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let config = home.path().join(".config/genoa");
    let fragment = config.join("waybar-drawer.jsonc");
    let previous = r#"{"group/genoa-apps":{"modules":["custom/menu"]}}"#;
    write_private_string(&fragment, previous)?;
    write_private_string(&config.join("drawer.toml"), "version = [")?;

    let output = render(home.path())?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("could not render the app drawer"),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(fragment)?, previous);
    assert!(config.join("niri-managed.kdl").is_file());
    assert!(config.join("sway-managed.conf").is_file());
    Ok(())
}

#[test]
fn compositor_failure_still_exits_with_error() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    fs::create_dir_all(home.path().join(".config/genoa/niri-managed.kdl"))?;

    let output = render(home.path())?;
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("could not render managed compositor config")
    );
    Ok(())
}
