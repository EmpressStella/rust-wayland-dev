use super::{LiveEnv, command};
use crate::traits::*;
use genoa_package_manager::{LEGACY_NVIDIA_AUR_PACKAGES, ensure_pinned_yay, install_aur_packages};
use std::{
    io::Seek,
    io::{Error, ErrorKind, Result},
    process::Stdio,
};
impl PackageManager for LiveEnv {
    fn is_package_installed(&self, package: &str) -> Result<bool> {
        command::pacman("-Q", package)
    }
    fn dependency_satisfied(&self, dependency: &str) -> Result<bool> {
        command::pacman("-T", dependency)
    }
    fn packages(&self, action: PackageAction, names: &[&str]) -> Result<()> {
        validate_packages(names)?;
        let flags: &[&str] = match action {
            PackageAction::Install => &["-S", "--needed", "--noconfirm"],
            PackageAction::Remove => &["-R", "--noconfirm"],
            PackageAction::RemoveDriverConflicts => &["-Rdd", "--noconfirm"],
        };
        command::run(
            command::elevated("pacman")
                .args(flags)
                .arg("--")
                .args(names),
        )
    }
    fn refresh_package_databases(&self) -> Result<()> {
        command::run(command::elevated("pacman").arg("-Sy"))
    }
    fn replace_jack2(&self) -> Result<()> {
        command::run(command::elevated("pacman").args([
            "-S",
            "--needed",
            "--noconfirm",
            "--ask=4",
            "pipewire-jack",
        ]))
    }
    fn install_pinned_clepsydre(&self) -> Result<()> {
        // Keep the download unprivileged and anonymous, including across sudo.
        let mut archive = tempfile::tempfile()?;
        command::run(
            command::system("curl")
                .args([
                    "-q",
                    "--fail",
                    "--location",
                    "--retry",
                    "3",
                    "--retry-delay",
                    "2",
                    "--proto",
                    "=https",
                    "--tlsv1.2",
                    "--max-filesize",
                    &super::package::MAX_SIZE.to_string(),
                    crate::update::CLEPSYDRE_PACKAGE_URL,
                ])
                .stdout(archive.try_clone()?),
        )?;
        archive.rewind()?;
        super::root::transact(
            &[
                crate::root_protocol::VERSION.into(),
                "install-clepsydre".into(),
            ],
            Some(archive),
        )
        .map(drop)
    }
    fn prepare_legacy_nvidia(&self) -> Result<()> {
        ensure_pinned_yay("legacy NVIDIA support")
    }
    fn install_legacy_nvidia(&self) -> Result<()> {
        install_aur_packages(LEGACY_NVIDIA_AUR_PACKAGES)?;
        let _ = install_aur_packages(&["lib32-nvidia-580xx-utils"]);
        Ok(())
    }
}
fn parse_unit_load_state(unit: &str, output: &str) -> Result<UnitLoadState> {
    match output.trim() {
        "loaded" => Ok(UnitLoadState::Loaded),
        "masked" => Ok(UnitLoadState::Masked),
        "not-found" => Ok(UnitLoadState::NotFound),
        other => Err(Error::new(
            ErrorKind::InvalidData,
            format!("Unexpected {unit} load state: {other:?}"),
        )),
    }
}

impl SystemServices for LiveEnv {
    fn authenticate(&self) -> Result<()> {
        command::run(command::system("sudo").arg("-v"))
    }
    fn reboot(&self) -> Result<()> {
        command::run(&mut command::elevated("reboot"))
    }
    fn unit_load_state(&self, unit: &str) -> Result<UnitLoadState> {
        validate_unit_name(unit)?;
        let output = command::output(command::system("systemctl").args([
            "show",
            "--property=LoadState",
            "--value",
            "--",
            unit,
        ]))?;
        parse_unit_load_state(unit, &output)
    }
    fn service(&self, action: ServiceAction, units: &[&str]) -> Result<()> {
        use ServiceAction::*;
        validate_service(action, units)?;
        let flags: &[&str] = match action {
            Enable => &["enable"],
            EnableNow => &["enable", "--now"],
            ForceEnable => &["enable", "--force"],
            Disable => &["disable"],
            DisableNow => &["disable", "--now"],
            Restart => &["restart"],
            Reload => &["daemon-reload"],
        };
        let mut cmd = command::elevated("systemctl");
        if matches!(action, Disable | DisableNow) {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
        command::run(cmd.args(flags).args(units))
    }
    fn set_login_shell_to_zsh(&self) -> Result<()> {
        let account = command::output(command::system("id").arg("-un"))?;
        let name = account.trim();
        if name.is_empty() || name == "root" || name.starts_with('-') {
            return Err(ErrorKind::InvalidInput.into());
        }
        command::run(command::elevated("chsh").args(["-s", "/usr/bin/zsh", name]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_recognized_load_states_are_accepted() {
        let parse = |output| parse_unit_load_state("example.service", output);
        assert_eq!(parse("loaded\n").unwrap(), UnitLoadState::Loaded);
        assert_eq!(parse("masked\n").unwrap(), UnitLoadState::Masked);
        assert_eq!(parse("not-found\n").unwrap(), UnitLoadState::NotFound);
        for output in ["", "error", "bad-setting", "loaded\nmasked\n"] {
            assert_eq!(parse(output).unwrap_err().kind(), ErrorKind::InvalidData);
        }
    }
}
