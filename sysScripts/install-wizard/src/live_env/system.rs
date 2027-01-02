use super::{LiveEnv, command};
use crate::traits::*;
use genoa_package_manager::{LEGACY_NVIDIA_AUR_PACKAGES, ensure_pinned_yay, install_aur_packages};
use std::{
    fs::File,
    io::{Error, ErrorKind, Result, Seek},
    process::{Output, Stdio},
    time::Duration,
};

// curl cannot discard partial bytes when retrying a redirected stdout stream.
// Only a successful attempt's anonymous file may reach the root worker.
fn download_clepsydre(
    mut transfer: impl FnMut(File) -> Result<Output>,
    retry_delay: Duration,
) -> Result<File> {
    let mut retries = 3;
    loop {
        let mut archive = tempfile::tempfile()?;
        let result = transfer(archive.try_clone()?)?;
        if result.status.success() {
            archive.rewind()?;
            return Ok(archive);
        }

        let diagnostic = String::from_utf8_lossy(&result.stderr);
        let retryable = match result.status.code() {
            // DNS, connection, HTTP/2, partial transfer, timeout and network I/O errors.
            Some(5..=7 | 16 | 18 | 28 | 52 | 55 | 56 | 92) => true,
            // --fail reports HTTP errors as exit 22. Retry transient responses only.
            Some(22) => matches!(
                diagnostic.lines().next(),
                Some("408" | "429" | "500" | "502" | "503" | "504" | "522" | "524")
            ),
            _ => false,
        };
        if !retryable || retries == 0 {
            return Err(Error::other(format!(
                "Clepsydre download failed ({}): {}",
                result.status,
                diagnostic.trim()
            )));
        }
        drop(archive);
        retries -= 1;
        std::thread::sleep(retry_delay);
    }
}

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
        let archive = download_clepsydre(
            |file| {
                command::system("curl")
                    .args([
                        "-q",
                        "--fail",
                        "--location",
                        "--silent",
                        // Keep the HTTP status and diagnostics out of the archive.
                        "--write-out",
                        "%{stderr}%{response_code}\n%{errormsg}",
                        "--proto",
                        "=https",
                        "--tlsv1.2",
                        "--max-filesize",
                        &super::package::MAX_SIZE.to_string(),
                        crate::update::CLEPSYDRE_PACKAGE_URL,
                    ])
                    .stdout(file)
                    .output()
            },
            Duration::from_secs(2),
        )?;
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

fn parse_unit_enablement_state(unit: &str, output: &Output) -> Result<UnitEnablementState> {
    use UnitEnablementState::*;
    // is-enabled uses exit 1 for both disabled units and query failures.
    // Require a single matching state before making an enablement decision.
    match (output.status.code(), output.stdout.trim_ascii()) {
        (Some(0), b"enabled") => Ok(Enabled),
        (Some(0), b"enabled-runtime") => Ok(EnabledRuntime),
        (Some(1), b"disabled") if output.stderr.trim_ascii().is_empty() => Ok(Disabled),
        (Some(1), b"masked") => Ok(Masked),
        (Some(1), b"masked-runtime") => Ok(MaskedRuntime),
        (Some(0), b"static") => Ok(Static),
        (Some(0), b"indirect") => Ok(Indirect),
        (Some(1), b"linked") => Ok(Linked),
        (Some(1), b"linked-runtime") => Ok(LinkedRuntime),
        (Some(0), b"alias") => Ok(Alias),
        (Some(0), b"generated") => Ok(Generated),
        (Some(0), b"transient") => Ok(Transient),
        (Some(4), b"not-found") => Ok(NotFound),
        _ => Err(Error::other(format!(
            "Cannot determine enablement of {unit} ({}): {:?} {}",
            output.status,
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim(),
        ))),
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
    fn unit_enablement_state(&self, unit: &str) -> Result<UnitEnablementState> {
        validate_unit_name(unit)?;
        let output = command::system("systemctl")
            .env("LC_ALL", "C")
            .args(["is-enabled", "--", unit])
            .output()?;
        parse_unit_enablement_state(unit, &output)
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
    use std::io::{Read, Write};
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    fn curl_result(code: i32, diagnostic: &str) -> Output {
        Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: Vec::new(),
            stderr: diagnostic.as_bytes().into(),
        }
    }

    #[test]
    fn clepsydre_retries_discard_partial_downloads_and_rewind_the_successful_file() {
        let mut attempts = 0;
        let mut archive = download_clepsydre(
            |mut file| {
                attempts += 1;
                assert_eq!(file.metadata()?.len(), 0);
                if attempts == 1 {
                    file.write_all(b"partial")?;
                    return Ok(curl_result(28, "200\nTimeout"));
                }
                file.write_all(b"complete")?;
                Ok(curl_result(0, "200\n"))
            },
            Duration::ZERO,
        )
        .unwrap();
        let mut bytes = Vec::new();
        archive.read_to_end(&mut bytes).unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(bytes, b"complete");
    }

    #[test]
    fn clepsydre_bounds_retries_and_stops_on_permanent_errors() {
        for (code, diagnostic, expected) in [
            (18, "200\nPartial transfer", 4),
            (22, "503\nUnavailable", 4),
            (22, "404\nNot found", 1),
            (60, "000\nCertificate error", 1),
            (63, "200\nFile too large", 1),
        ] {
            let mut attempts = 0;
            let error = download_clepsydre(
                |_| {
                    attempts += 1;
                    Ok(curl_result(code, diagnostic))
                },
                Duration::ZERO,
            )
            .unwrap_err();
            assert_eq!(attempts, expected);
            assert!(error.to_string().contains(diagnostic));
        }
    }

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

    #[test]
    fn enablement_requires_matching_systemctl_status_and_output() {
        use UnitEnablementState::*;
        let parse = |code, stdout: &str, stderr: &str| {
            parse_unit_enablement_state(
                "nvidia-suspend.service",
                &Output {
                    status: ExitStatus::from_raw(code << 8),
                    stdout: stdout.as_bytes().into(),
                    stderr: stderr.as_bytes().into(),
                },
            )
        };
        for (code, state, expected) in [
            (0, "enabled\n", Enabled),
            (0, "enabled-runtime\n", EnabledRuntime),
            (1, "disabled\n", Disabled),
            (1, "masked\n", Masked),
            (1, "masked-runtime\n", MaskedRuntime),
            (0, "static\n", Static),
            (0, "indirect\n", Indirect),
            (1, "linked\n", Linked),
            (1, "linked-runtime\n", LinkedRuntime),
            (0, "alias\n", Alias),
            (0, "generated\n", Generated),
            (0, "transient\n", Transient),
            (4, "not-found\n", NotFound),
        ] {
            assert_eq!(parse(code, state, "").unwrap(), expected);
        }
        for (code, output) in [
            (1, ""),
            (0, "disabled"),
            (1, "disabled\nmasked"),
            (1, "bad"),
            (4, "disabled"),
        ] {
            assert!(parse(code, output, "").is_err());
        }
        for output in ["", "disabled\n"] {
            let error = parse(1, output, "Permission denied").unwrap_err();
            assert!(error.to_string().contains("Permission denied"));
        }
    }
}
