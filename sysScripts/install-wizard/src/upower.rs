//! Keep UPower shutdown in sync with battery-daemon's 15% and 10% warnings.
use crate::traits::{RootFiles, ServiceAction, SystemProbe, SystemServices};
use std::collections::HashMap;
use std::io::{Error, Result};
use std::path::Path;

const MAIN: &str = "/etc/UPower/UPower.conf";
const DIRECTORY: &str = "/etc/UPower/UPower.conf.d";
pub(crate) const GENOA_OVERRIDE: &str = "/etc/UPower/UPower.conf.d/99-zz-genoa-battery.conf";
const MARKER: &str = "# Managed by Genoa for battery shutdown\n";

// UPower falls back to 20/5/2 unless low > critical > action.
const POLICY: [(&str, &str); 5] = [
    ("UsePercentageForPolicy", "true"),
    ("PercentageLow", "15.0"),
    ("PercentageCritical", "10.0"),
    ("PercentageAction", "5.0"),
    ("CriticalPowerAction", "PowerOff"),
];

/// Include the section header so missing keys can be inserted even in an empty section.
fn upower_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut in_group = false;
    text.lines().enumerate().filter(move |(_, line)| {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_group = line == "[UPower]";
        }
        in_group
    })
}

fn assignment(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once('=')?;
    Some((key.trim(), value.trim_start()))
}

/// Only active assignments count. Like GLib, use the last value for each key.
fn policy_matches(text: &str) -> HashMap<&'static str, bool> {
    let mut settings = HashMap::new();
    for (key, value) in upower_lines(text).filter_map(|(_, line)| assignment(line)) {
        if let Some((name, desired)) = POLICY.into_iter().find(|(name, _)| *name == key) {
            let matches = match name {
                "UsePercentageForPolicy" => matches!(value.trim_end(), "true" | "1"),
                "CriticalPowerAction" => value == desired,
                _ => value.parse::<f64>().ok() == desired.parse::<f64>().ok(),
            };
            settings.insert(name, matches);
        }
    }
    settings
}

fn corrected_config(text: &str) -> String {
    let mut lines: Vec<_> = text.lines().map(|line| Some(line.to_string())).collect();
    let mut end = upower_lines(text)
        .last()
        .map(|(i, _)| i + 1)
        .unwrap_or_else(|| {
            lines.push(Some("[UPower]".into()));
            lines.len()
        });
    let mut missing = Vec::new();
    for (key, value) in POLICY {
        let matches_key = |line: &str| assignment(line).is_some_and(|(name, _)| name == key);
        let mut active = upower_lines(text).filter(|(_, line)| matches_key(line));
        let target = active.next().or_else(|| {
            upower_lines(text)
                .find(|(_, line)| line.trim_start().strip_prefix('#').is_some_and(matches_key))
        });
        let setting = Some(format!("{key}={value}"));
        if let Some((i, _)) = target {
            lines[i] = setting;
            for (duplicate, _) in active {
                lines[duplicate] = None;
            }
        } else {
            missing.push(setting);
        }
    }
    while end > 0 && lines[end - 1].as_deref().is_some_and(str::is_empty) {
        end -= 1;
    }
    lines.splice(end..end, missing);
    let mut result = lines.into_iter().flatten().collect::<Vec<_>>().join("\n");
    if text.ends_with('\n') {
        result.push('\n');
    }
    result
}

// UPower only reads NN-name.conf snippets, in bytewise filename order.
fn is_override(name: &str) -> bool {
    let Some((prefix, label)) = name.strip_suffix(".conf").and_then(|s| s.split_once('-')) else {
        return false;
    };
    prefix.len() == 2
        && prefix.bytes().all(|b| b.is_ascii_digit())
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn configure_upower(
    sys: &(impl SystemProbe + RootFiles + SystemServices),
) -> Result<()> {
    let read_config = |path: &Path| {
        sys.read_file_to_string(path)
            .map_err(|e| Error::new(e.kind(), format!("Cannot read {}: {e}", path.display())))
    };
    let main = read_config(Path::new(MAIN))?;
    let current = policy_matches(&main);
    let dir = Path::new(DIRECTORY);
    let mut overrides = HashMap::new();
    let mut managed = None;
    if sys.directory_present(dir)? {
        for name in sys
            .list_dir_file_names(dir)?
            .into_iter()
            .filter(|s| is_override(s))
        {
            let path = dir.join(name);
            let text = read_config(&path)?;
            for (key, matches) in policy_matches(&text) {
                overrides.insert(key, (path.clone(), matches));
            }
            if path == Path::new(GENOA_OVERRIDE) {
                managed = Some(text);
            }
        }
    }

    let mut repair_main = false;
    let mut repair_override = false;
    for (key, _) in POLICY {
        match overrides.get(key) {
            Some((path, false)) if path.as_path() > Path::new(GENOA_OVERRIDE) => {
                return Err(Error::other(format!(
                    "{} overrides {key} after Genoa's policy",
                    path.display()
                )));
            }
            Some((_, false)) => repair_override = true,
            Some((_, true)) => {}
            None => repair_main |= current.get(key) != Some(&true),
        }
    }

    let mut changed = false;
    if repair_override {
        // Never edit arbitrary administrator snippets or take over an existing file.
        let text = managed.as_deref().unwrap_or(MARKER);
        if !text.starts_with(MARKER) {
            return Err(Error::other(format!(
                "Refusing to replace unmanaged {GENOA_OVERRIDE}"
            )));
        }
        changed = sys.install_string_to_root_file(
            Path::new(GENOA_OVERRIDE),
            &corrected_config(text),
            "644",
        )?;
    }
    // A new override covers all five settings, but UPower can only override
    // keys that already exist in the main file.
    if current.len() != POLICY.len() || (repair_main && !repair_override) {
        changed |=
            sys.install_string_to_root_file(Path::new(MAIN), &corrected_config(&main), "644")?;
    }
    if changed {
        sys.service(ServiceAction::Restart, &["upower.service"]).map_err(|e| {
            Error::new(e.kind(), format!("Policy saved. Restart upower.service or reboot to apply it. Restart failed: {e}"))
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_env::{MockEnv, Operation as Op};

    const CORRECT: &str = "[UPower]\nUsePercentageForPolicy=true\nPercentageLow=15.0\nPercentageCritical=10.0\nPercentageAction=5.0\nCriticalPowerAction=PowerOff\n";
    const ARCH: &str = "[UPower]\nUsePercentageForPolicy=true\nPercentageLow=20.0\nPercentageCritical=5.0\nPercentageAction=2.0\nCriticalPowerAction=HybridSleep\n";

    fn config(main: &str) -> MockEnv {
        let env = MockEnv::default();
        env.fs.borrow_mut().insert(MAIN.into(), main.into());
        env
    }

    fn snippet(env: &MockEnv, name: &str, text: &str) {
        env.fs
            .borrow_mut()
            .insert(format!("{DIRECTORY}/{name}"), text.into());
    }

    fn assert_no_change(env: &MockEnv) {
        env.operations.borrow_mut().clear();
        configure_upower(env).unwrap();
        assert!(env.operations.borrow().is_empty());
    }

    #[test]
    fn repairs_arch_defaults_and_previous_genoa_policy_once() {
        for original in [
            ARCH.to_string(),
            ARCH.replace("2.0", "5.0")
                .replace("HybridSleep", "PowerOff"),
            CORRECT.replace("true", "false"),
        ] {
            let env = config(&original);
            configure_upower(&env).unwrap();
            assert_eq!(env.fs.borrow()[MAIN], CORRECT);
            assert_eq!(
                *env.operations.borrow(),
                [
                    Op::publish(MAIN, 0o644),
                    Op::service(ServiceAction::Restart, &["upower.service"]),
                ]
            );
            assert_no_change(&env);
        }
    }

    #[test]
    fn matches_complete_keys_and_values_only_in_upower_group() {
        let original = format!(
            "{}PercentageActionOther=7\n# PercentageAction = 10\n[Other]\nPercentageAction=3\n",
            CORRECT
                .replace("5.0\nCriticalPower", "5.05\nCriticalPower")
                .replace("PowerOff", "PowerOffLater")
        );
        let env = config(&original);
        configure_upower(&env).unwrap();
        assert_eq!(
            env.fs.borrow()[MAIN],
            format!(
                "{CORRECT}PercentageActionOther=7\n# PercentageAction = 10\n[Other]\nPercentageAction=3\n"
            )
        );
        assert_no_change(&env);
    }

    #[test]
    fn preserves_defaults_and_removes_duplicate_active_settings() {
        let env = config(
            "[UPower]\n# PercentageLow=20\nPercentageAction=5.0\nPercentageLow=20\nPercentageCritical=5\nPercentageAction = 5\n#CriticalPowerAction=Hibernate\nCriticalPowerAction=PowerOff\nCriticalPowerAction=PowerOff",
        );
        configure_upower(&env).unwrap();
        assert_eq!(
            env.fs.borrow()[MAIN],
            "[UPower]\n# PercentageLow=20\nPercentageAction=5.0\nPercentageLow=15.0\nPercentageCritical=10.0\n#CriticalPowerAction=Hibernate\nCriticalPowerAction=PowerOff\nUsePercentageForPolicy=true"
        );
        assert_no_change(&env);
    }

    #[test]
    fn activates_only_one_default_and_inserts_missing_keys_in_the_right_group() {
        let env = config(
            "[UPower]\n# CriticalPowerAction = Hibernate\n#CriticalPowerAction=HybridSleep\n\n[Other]\nIgnoreLid=true\n",
        );
        configure_upower(&env).unwrap();
        assert_eq!(
            env.fs.borrow()[MAIN],
            "[UPower]\nCriticalPowerAction=PowerOff\n#CriticalPowerAction=HybridSleep\nUsePercentageForPolicy=true\nPercentageLow=15.0\nPercentageCritical=10.0\nPercentageAction=5.0\n\n[Other]\nIgnoreLid=true\n"
        );
        assert_no_change(&env);
    }

    #[test]
    fn leaves_equivalent_settings_and_unrelated_files_alone() {
        let original = CORRECT.replace(".0", "").replace('=', " = ");
        let env = config(&original);
        for name in [
            "README.md",
            "override.conf",
            "1-test.conf",
            "90-local.conf.pacnew",
            "99-a.b.conf",
        ] {
            snippet(&env, name, "[UPower]\nPercentageAction=2\n");
        }
        snippet(&env, "90-local.conf", "[Other]\nPercentageCritical=5\n");
        assert_no_change(&env);
        assert_eq!(env.fs.borrow()[MAIN], original);
    }

    #[test]
    fn respects_effective_policy_across_sorted_overrides() {
        let env = config(ARCH);
        snippet(
            &env,
            "90-local.conf",
            "[UPower]\nPercentageAction=5\nCriticalPowerAction=PowerOff\n",
        );
        snippet(
            &env,
            "50-first.conf",
            "[UPower]\nPercentageLow=15\nPercentageCritical=10\nPercentageAction=3\n",
        );
        assert_no_change(&env);
        assert_eq!(env.fs.borrow()[MAIN], ARCH);
    }

    #[test]
    fn fills_missing_main_keys_even_when_overridden() {
        let env = config("[UPower]\n");
        snippet(&env, "80-local.conf", CORRECT);
        configure_upower(&env).unwrap();
        assert_eq!(env.fs.borrow()[MAIN], CORRECT);
        assert_no_change(&env);
    }

    #[test]
    fn repairs_both_files_before_restarting_once() {
        let env = config("[UPower]\nPercentageCritical=5\n");
        snippet(&env, "80-local.conf", ARCH);
        configure_upower(&env).unwrap();
        assert_eq!(
            env.fs.borrow()[MAIN],
            "[UPower]\nPercentageCritical=10.0\nUsePercentageForPolicy=true\nPercentageLow=15.0\nPercentageAction=5.0\nCriticalPowerAction=PowerOff\n"
        );
        assert_eq!(
            env.fs.borrow()[GENOA_OVERRIDE],
            format!("{MARKER}{CORRECT}")
        );
        assert_eq!(
            *env.operations.borrow(),
            [
                Op::publish(GENOA_OVERRIDE, 0o644),
                Op::publish(MAIN, 0o644),
                Op::service(ServiceAction::Restart, &["upower.service"]),
            ]
        );
        assert_no_change(&env);
    }

    #[test]
    fn unreadable_override_stops_before_changes() {
        let mut env = config(ARCH);
        snippet(&env, "80-local.conf", CORRECT);
        env.unreadable_files
            .insert(format!("{DIRECTORY}/80-local.conf"));
        let error = configure_upower(&env).unwrap_err();
        assert!(error.to_string().contains("80-local.conf"));
        assert!(env.operations.borrow().is_empty());
    }

    #[test]
    fn conflicting_override_gets_a_single_managed_file_and_one_restart() {
        let env = config(CORRECT);
        snippet(&env, "90-local.conf", ARCH);
        configure_upower(&env).unwrap();
        assert_eq!(
            env.fs.borrow()[GENOA_OVERRIDE],
            format!("{MARKER}{CORRECT}")
        );
        assert_eq!(
            env.fs.borrow()["/etc/UPower/UPower.conf.d/90-local.conf"],
            ARCH
        );
        assert_eq!(
            *env.operations.borrow(),
            [
                Op::publish(GENOA_OVERRIDE, 0o644),
                Op::service(ServiceAction::Restart, &["upower.service"]),
            ]
        );
        assert_no_change(&env);
    }

    #[test]
    fn reports_unresolvable_conflicts_without_overwriting_user_files() {
        for name in ["99-zzz-local.conf", "99-zz-genoa-battery.conf"] {
            let env = config(ARCH);
            snippet(&env, name, "[UPower]\nPercentageCritical=5\n");
            let error = configure_upower(&env).unwrap_err();
            assert!(error.to_string().contains(name));
            assert!(env.operations.borrow().is_empty());
        }
    }
}
