//! winget manifest generation: the three-file set (version,
//! installer, defaultLocale) for the community repository.
//! YAML is emitted by hand with every string double-quoted, so
//! values like `1.10` can never be re-parsed as a float.

use std::path::Path;

use crate::config::{InstallerSpec, ScopePolicy};
use crate::error::{Error, Result};

#[derive(Debug, Clone, Default)]
pub struct WingetOptions {
    pub package_id: Option<String>,
    pub arch: String,
    pub manifest_version: String,
    pub release_notes_url: Option<String>,
    pub release_date: Option<String>,
    pub require_explicit_upgrade: Option<bool>,
    /// For scope="both" packages: "user" or "machine" to emit one
    /// node, or None to emit both nodes.
    pub scope: Option<String>,
}

pub fn is_valid_package_identifier(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|part| {
            !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

fn yaml_quote(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn field(out: &mut String, indent: usize, key: &str, value: &str) {
    out.push_str(&" ".repeat(indent));
    out.push_str(key);
    out.push_str(": ");
    out.push_str(&yaml_quote(value));
    out.push('\n');
}

fn list_field(out: &mut String, indent: usize, key: &str, values: &[String]) {
    if values.is_empty() {
        return;
    }
    out.push_str(&" ".repeat(indent));
    out.push_str(key);
    out.push_str(":\n");
    for value in values {
        out.push_str(&" ".repeat(indent));
        out.push_str("- ");
        out.push_str(&yaml_quote(value));
        out.push('\n');
    }
}

/// Generate the three manifest files. Returns (file name, content)
/// pairs plus warnings for the caller to print.
/// Generated manifest files (name, content) plus warnings.
pub type WingetManifests = (Vec<(String, String)>, Vec<String>);

pub fn generate_manifests(
    spec: &InstallerSpec,
    installer_path: &Path,
    installer_url: &str,
    options: &WingetOptions,
) -> Result<WingetManifests> {
    let mut warnings = Vec::new();
    let winget = spec.winget.clone().unwrap_or_default();
    let package_id = options
        .package_id
        .clone()
        .or_else(|| winget.package_identifier.clone())
        .ok_or_else(|| {
            Error::Config(vec![
                "winget package identifier is required: set [winget] package_identifier (e.g. \"Publisher.Package\") or pass --package-id".into(),
            ])
        })?;
    if !is_valid_package_identifier(&package_id) {
        return Err(Error::Config(vec![format!(
            "winget package identifier '{package_id}' must look like Publisher.Package"
        )]));
    }
    if !installer_url.starts_with("https://") {
        return Err(Error::Config(vec![
            "winget installer URL must be an https:// URL".into(),
        ]));
    }
    if installer_url.to_ascii_lowercase().contains("latest") {
        warnings.push(
            "installer URL contains 'latest'; winget needs a versioned, immutable URL".into(),
        );
    }
    let arch = if options.arch.is_empty() {
        "x64"
    } else {
        &options.arch
    };
    if !matches!(arch, "x64" | "arm64" | "x86" | "neutral") {
        return Err(Error::Config(vec![format!(
            "winget arch '{arch}' is not x64/arm64/x86/neutral"
        )]));
    }
    let manifest_version = if options.manifest_version.is_empty() {
        "1.12.0"
    } else {
        &options.manifest_version
    };
    let license = winget.license.clone().ok_or_else(|| {
        Error::Config(vec![
            "[winget] license is required for the community repository".into(),
        ])
    })?;
    let short_description = winget.short_description.clone().ok_or_else(|| {
        Error::Config(vec![
            "[winget] short_description is required for the community repository".into(),
        ])
    })?;
    if short_description.chars().count() > 100 {
        warnings.push("winget short_description is over 100 characters".into());
    }
    if spec.app.publisher.trim().is_empty() {
        return Err(Error::Config(vec![
            "app.publisher is required for winget manifests".into(),
        ]));
    }
    if spec.dependencies.iter().any(|d| {
        d.effective_action() == crate::config::DependencyAction::Install && d.url.is_some()
    }) {
        warnings.push(
            "config downloads dependency installers during silent install; winget validation may block this — consider [[winget.dependencies]]".into(),
        );
    }
    if let Some(update) = &spec.update {
        if update.channel() != "stable" {
            warnings.push(format!(
                "update channel is '{}'; winget has no channel field — publish beta under a separate package identifier",
                update.channel()
            ));
        }
    }

    // Hash the real installer and cross-check it against the config.
    let data = std::fs::read(installer_path)?;
    let sha256 = crate::package::sha256_hex(&data).to_ascii_uppercase();
    if let Ok(opened) = crate::package::Package::open(installer_path) {
        let packed = &opened.manifest.spec.app;
        if packed.id != spec.app.id
            || packed.version != spec.app.version
            || packed.name != spec.app.name
        {
            return Err(Error::Config(vec![format!(
                "installer {} contains {} {} ({}), config is {} {} ({})",
                installer_path.display(),
                packed.name,
                packed.version,
                packed.id,
                spec.app.name,
                spec.app.version,
                spec.app.id
            )]));
        }
        if opened.authenticode.is_none() {
            warnings.push(
                "installer is not Authenticode-signed; the community repository will likely reject it".into(),
            );
        }
    }

    let version = &spec.app.version;
    let locale = winget.locale.clone().unwrap_or_else(|| "en-US".into());
    let require_explicit = options
        .require_explicit_upgrade
        .or(winget.require_explicit_upgrade)
        .unwrap_or_else(|| {
            spec.update
                .as_ref()
                .map(|u| u.enabled && u.feed_url.is_some())
                .unwrap_or(false)
        });
    if require_explicit {
        warnings.push(
            "RequireExplicitUpgrade is on: winget upgrade --all will skip this package so the feed rollout stays in control".into(),
        );
    }

    // ---- installer manifest ----
    let mut installer = String::new();
    installer.push_str("# Created with DropKit\n");
    installer.push_str(&format!(
        "# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.{manifest_version}.schema.json\n"
    ));
    field(&mut installer, 0, "PackageIdentifier", &package_id);
    field(&mut installer, 0, "PackageVersion", version);
    list_field(&mut installer, 0, "Platform", &["Windows.Desktop".into()]);
    field(&mut installer, 0, "MinimumOSVersion", "10.0.17763.0");
    field(&mut installer, 0, "InstallerType", "exe");
    let scopes: Vec<&str> = match (spec.app.scope, options.scope.as_deref()) {
        (ScopePolicy::User, _) => vec!["user"],
        (ScopePolicy::Machine, _) => vec!["machine"],
        (ScopePolicy::Both, Some("user")) => vec!["user"],
        (ScopePolicy::Both, Some("machine")) => vec!["machine"],
        (ScopePolicy::Both, Some(other)) => {
            return Err(Error::Config(vec![format!(
                "winget scope '{other}' must be user or machine"
            )]))
        }
        (ScopePolicy::Both, None) => vec!["user", "machine"],
    };
    if scopes.len() == 1 {
        field(&mut installer, 0, "Scope", scopes[0]);
    }
    list_field(
        &mut installer,
        0,
        "InstallModes",
        &[
            "interactive".into(),
            "silent".into(),
            "silentWithProgress".into(),
        ],
    );
    installer.push_str("InstallerSwitches:\n");
    field(&mut installer, 2, "Silent", "/silent");
    field(&mut installer, 2, "SilentWithProgress", "/passive");
    field(
        &mut installer,
        2,
        "InstallLocation",
        "/dir=\"<INSTALLPATH>\"",
    );
    field(&mut installer, 2, "Log", "/log=\"<LOGPATH>\"");
    field(&mut installer, 2, "Repair", "/repair");
    field(&mut installer, 0, "UpgradeBehavior", "install");
    if scopes == ["user"] {
        field(
            &mut installer,
            0,
            "ElevationRequirement",
            "elevationProhibited",
        );
    } else if scopes.len() == 1 {
        field(&mut installer, 0, "ElevationRequirement", "elevatesSelf");
    }
    if require_explicit {
        installer.push_str("RequireExplicitUpgrade: true\n");
    }
    let protocols: Vec<String> = spec.protocols.iter().map(|p| p.scheme.clone()).collect();
    list_field(&mut installer, 0, "Protocols", &protocols);
    let extensions: Vec<String> = spec
        .associations
        .iter()
        .map(|a| a.extension.trim_start_matches('.').to_string())
        .collect();
    list_field(&mut installer, 0, "FileExtensions", &extensions);
    list_field(&mut installer, 0, "Commands", &winget.commands);
    if !winget.dependencies.is_empty() {
        installer.push_str("Dependencies:\n  PackageDependencies:\n");
        for dep in &winget.dependencies {
            installer.push_str(&format!("  - PackageIdentifier: {}\n", yaml_quote(&dep.id)));
            if let Some(min) = &dep.minimum_version {
                field(&mut installer, 4, "MinimumVersion", min);
            }
        }
    }
    installer.push_str("ExpectedReturnCodes:\n");
    for (code, response) in [
        (6, "downgrade"),
        (7, "missingDependency"),
        (3010, "rebootRequiredToFinish"),
    ] {
        installer.push_str(&format!("- InstallerReturnCode: {code}\n"));
        field(&mut installer, 2, "ReturnResponse", response);
    }
    if let Some(date) = &options.release_date {
        field(&mut installer, 0, "ReleaseDate", date);
    }
    if let Some(main_exe) = &spec.app.main_exe {
        installer.push_str("InstallationMetadata:\n  Files:\n");
        installer.push_str(&format!(
            "  - RelativeFilePath: {}\n    FileType: \"launch\"\n",
            yaml_quote(&main_exe.replace('/', "\\"))
        ));
        installer
            .push_str("  - RelativeFilePath: \"uninstall.exe\"\n    FileType: \"uninstall\"\n");
    }
    installer.push_str("Installers:\n");
    for scope in &scopes {
        installer.push_str(&format!("- Architecture: {}\n", yaml_quote(arch)));
        if scopes.len() > 1 {
            field(&mut installer, 2, "Scope", scope);
            field(
                &mut installer,
                2,
                "ElevationRequirement",
                if *scope == "user" {
                    "elevationProhibited"
                } else {
                    "elevatesSelf"
                },
            );
            installer.push_str("  InstallerSwitches:\n");
            field(
                &mut installer,
                4,
                "Silent",
                &format!("/silent /scope={scope}"),
            );
            field(
                &mut installer,
                4,
                "SilentWithProgress",
                &format!("/passive /scope={scope}"),
            );
        }
        field(&mut installer, 2, "InstallerUrl", installer_url);
        field(&mut installer, 2, "InstallerSha256", &sha256);
        field(&mut installer, 2, "ProductCode", &spec.app.id);
        installer.push_str("  AppsAndFeaturesEntries:\n");
        installer.push_str(&format!(
            "  - DisplayName: {}\n",
            yaml_quote(&spec.app.name)
        ));
        field(&mut installer, 4, "Publisher", &spec.app.publisher);
        field(&mut installer, 4, "ProductCode", &spec.app.id);
        field(&mut installer, 4, "InstallerType", "exe");
    }
    field(&mut installer, 0, "ManifestType", "installer");
    field(&mut installer, 0, "ManifestVersion", manifest_version);

    // ---- defaultLocale manifest ----
    let mut locale_yaml = String::new();
    locale_yaml.push_str("# Created with DropKit\n");
    locale_yaml.push_str(&format!(
        "# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.{manifest_version}.schema.json\n"
    ));
    field(&mut locale_yaml, 0, "PackageIdentifier", &package_id);
    field(&mut locale_yaml, 0, "PackageVersion", version);
    field(&mut locale_yaml, 0, "PackageLocale", &locale);
    field(&mut locale_yaml, 0, "Publisher", &spec.app.publisher);
    if let Some(v) = &winget.publisher_url {
        field(&mut locale_yaml, 0, "PublisherUrl", v);
    }
    if let Some(v) = &winget.publisher_support_url {
        field(&mut locale_yaml, 0, "PublisherSupportUrl", v);
    }
    if let Some(v) = &winget.author {
        field(&mut locale_yaml, 0, "Author", v);
    }
    field(&mut locale_yaml, 0, "PackageName", &spec.app.name);
    if let Some(v) = &winget.package_url {
        field(&mut locale_yaml, 0, "PackageUrl", v);
    }
    field(&mut locale_yaml, 0, "License", &license);
    if let Some(v) = &winget.license_url {
        field(&mut locale_yaml, 0, "LicenseUrl", v);
    }
    if let Some(v) = &winget.copyright {
        field(&mut locale_yaml, 0, "Copyright", v);
    }
    if let Some(v) = &winget.copyright_url {
        field(&mut locale_yaml, 0, "CopyrightUrl", v);
    }
    field(&mut locale_yaml, 0, "ShortDescription", &short_description);
    if let Some(description) = &winget.description {
        if description.contains('\n') {
            locale_yaml.push_str("Description: |-\n");
            for line in description.lines() {
                locale_yaml.push_str("  ");
                locale_yaml.push_str(line);
                locale_yaml.push('\n');
            }
        } else {
            field(&mut locale_yaml, 0, "Description", description);
        }
    }
    if let Some(v) = &winget.moniker {
        field(&mut locale_yaml, 0, "Moniker", v);
    }
    list_field(&mut locale_yaml, 0, "Tags", &winget.tags);
    if let Some(v) = &options.release_notes_url {
        field(&mut locale_yaml, 0, "ReleaseNotesUrl", v);
    }
    field(&mut locale_yaml, 0, "ManifestType", "defaultLocale");
    field(&mut locale_yaml, 0, "ManifestVersion", manifest_version);

    // ---- version manifest ----
    let mut version_yaml = String::new();
    version_yaml.push_str("# Created with DropKit\n");
    version_yaml.push_str(&format!(
        "# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.{manifest_version}.schema.json\n"
    ));
    field(&mut version_yaml, 0, "PackageIdentifier", &package_id);
    field(&mut version_yaml, 0, "PackageVersion", version);
    field(&mut version_yaml, 0, "DefaultLocale", &locale);
    field(&mut version_yaml, 0, "ManifestType", "version");
    field(&mut version_yaml, 0, "ManifestVersion", manifest_version);

    Ok((
        vec![
            (format!("{package_id}.yaml"), version_yaml),
            (format!("{package_id}.installer.yaml"), installer),
            (format!("{package_id}.locale.{locale}.yaml"), locale_yaml),
        ],
        warnings,
    ))
}

/// winget-pkgs repository layout directory for a package/version.
pub fn repo_layout_dir(package_id: &str, version: &str) -> std::path::PathBuf {
    let first = package_id
        .chars()
        .next()
        .map(|c| c.to_ascii_lowercase().to_string())
        .unwrap_or_default();
    let mut dir = std::path::PathBuf::from("manifests").join(first);
    for part in package_id.split('.') {
        dir.push(part);
    }
    dir.push(version);
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_three_quoted_manifests() {
        let spec = InstallerSpec::from_toml(
            r#"
[app]
name = "Hello App"
version = "1.10.0"
publisher = "Example"
id = "com.example.hello-app"
main_exe = "hello.exe"
[[files]]
source = "hello.txt"
[update]
feed_url = "https://example.com/feed.json"
[winget]
package_identifier = "Example.HelloApp"
license = "MIT"
short_description = "A hello app."
"#,
        )
        .unwrap();
        let dir = std::env::temp_dir().join(format!("dropkit-winget-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let installer = dir.join("HelloSetup.exe");
        std::fs::write(&installer, b"fake setup").unwrap();
        let (files, _warnings) = generate_manifests(
            &spec,
            &installer,
            "https://example.com/releases/1.10.0/HelloSetup.exe",
            &WingetOptions::default(),
        )
        .unwrap();
        assert_eq!(files.len(), 3);
        let installer_yaml = &files[1].1;
        assert!(installer_yaml.contains("PackageVersion: \"1.10.0\""));
        assert!(installer_yaml.contains("SilentWithProgress: \"/passive\""));
        assert!(installer_yaml.contains("RequireExplicitUpgrade: true"));
        assert!(installer_yaml.contains("ProductCode: \"com.example.hello-app\""));
        assert_eq!(
            repo_layout_dir("Example.HelloApp", "1.10.0"),
            std::path::PathBuf::from("manifests/e/Example/HelloApp/1.10.0")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
