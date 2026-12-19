use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const TOOLS_FILE: &str = "tools.json";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ExternalTool {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

pub fn load_external_tools(path: &Path) -> Vec<ExternalTool> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&content).unwrap_or_default()
}

pub fn expand_args(args: &[String], current_dir: &Path) -> Vec<String> {
    let dir_str = current_dir.to_string_lossy();
    args.iter().map(|a| a.replace("{path}", &dir_str)).collect()
}

/// 同ディレクトリの `search.exe` をカレントパス付きで起動する（参照は手放す）
pub fn launch_search_tool(current_dir: &Path) -> Result<(), String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from));

    let candidate = exe_dir.map(|d| {
        #[cfg(windows)]
        {
            d.join("search.exe")
        }
        #[cfg(not(windows))]
        {
            d.join("search")
        }
    });

    if let Some(bin) = candidate.filter(|p| p.exists()) {
        Command::new(bin)
            .arg(current_dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("ChainFlow Search の起動に失敗しました: {}", e))
    } else {
        Err(
            "search バイナリが見つかりません（cargo build --bins でビルドしてください）。"
                .to_string(),
        )
    }
}

pub fn launch_terminal(current_dir: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        // cmd.exe は UNC パス（\\server\share）をカレントにできず C:\Windows で開いてしまうため、
        // PowerShell を直接起動して Set-Location で移動する
        Command::new("powershell.exe")
            .args(["-NoExit", "-Command", &powershell_set_location(current_dir)])
            .current_dir(current_dir)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("ターミナルの起動に失敗しました: {}", e))
    }
    #[cfg(not(windows))]
    {
        let _ = current_dir;
        Err("このOSではターミナル起動が未対応です。".to_string())
    }
}

/// PowerShell の単一引用符リテラルでパスへ移動するコマンドを作る（`'` は `''` にエスケープ）
pub fn powershell_set_location(dir: &Path) -> String {
    format!(
        "Set-Location -LiteralPath '{}'",
        dir.to_string_lossy().replace('\'', "''")
    )
}

pub fn launch_external_tool(tool: &ExternalTool, current_dir: &Path) -> Result<(), String> {
    let expanded = expand_args(&tool.args, current_dir);
    Command::new(&tool.command)
        .args(&expanded)
        .current_dir(current_dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("ツール '{}' の起動に失敗しました: {}", tool.name, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_set_location_escapes_quotes() {
        assert_eq!(
            powershell_set_location(Path::new(r"\\srv\share\it's")),
            r"Set-Location -LiteralPath '\\srv\share\it''s'"
        );
    }

    #[test]
    fn expand_args_replaces_path_placeholder() {
        let args = vec![
            "--dir".to_string(),
            "{path}".to_string(),
            "open:{path}".to_string(),
        ];
        let expanded = expand_args(&args, Path::new("E:\\Work\\Proj"));
        assert_eq!(
            expanded,
            vec!["--dir", "E:\\Work\\Proj", "open:E:\\Work\\Proj"]
        );
    }
}
