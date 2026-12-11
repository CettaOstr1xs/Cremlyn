use std::fs;
use std::os::unix::fs::symlink;

use super::protected_paths::{FileAccess, authorize_with_config};

#[test]
fn agent_paths_protect_credentials_and_allow_non_secret_settings()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("cremlyn-protected-paths-{}", std::process::id()));
    let config = root.join("alternate-xdg").join("cremlyn");
    fs::create_dir_all(&config)?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let secret = config.join("custom-ai-providers.json");
        fs::write(&secret, "fake-key")?;
        let alias = root.join("ordinary.txt");
        symlink(&secret, &alias)?;
        let settings = config.join("theme.txt");
        fs::write(&settings, "butter")?;
        for path in [
            secret,
            alias,
            config.join("remotes.json"),
            config.join("databases.json"),
            config.join("custom-ai-providers.10.9.tmp"),
            root.join(".env.local"),
        ] {
            assert!(
                authorize_with_config(&path, FileAccess::Read, &config).is_err(),
                "{path:?}"
            );
            assert!(
                authorize_with_config(&path, FileAccess::Write, &config).is_err(),
                "{path:?}"
            );
        }
        assert_eq!(
            authorize_with_config(&settings, FileAccess::Read, &config)?,
            settings.canonicalize()?
        );
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}
