//! 构建脚本：把 nx-rt 发布版本号注入二进制（`INPUT_AGENT_VERSION`）。
//!
//! 版本号单一来源是 `client/package.json`（npm 包版本 = git tag = GitHub Release，
//! 见 README「版本纪律」）。monorepo 里直接从 `../../client/package.json` 读取，
//! 每次构建自动跟随发版 bump，不需要两处手改；单独拷出 crate 构建时读不到文件，
//! 回退 Cargo.toml 的 crate 版本，构建不失败。
//!
//! 注入引擎在 ping 应答和启动日志里上报该版本号，`nx-rt doctor` 会显示为
//! 「注入引擎：<path>（vX.Y.Z）」，用于识别 npx 缓存里残留的旧二进制。

use std::path::PathBuf;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let pkg_json: PathBuf = PathBuf::from(manifest_dir).join("../../client/package.json");
    // 发版改 client/package.json 时让依赖它的构建失效，避免增量缓存沿用旧版本号
    println!("cargo:rerun-if-changed={}", pkg_json.display());

    let version = std::fs::read_to_string(&pkg_json)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| {
            v.get("version")
                .and_then(|x| x.as_str())
                .map(str::to_string)
        })
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("CARGO_PKG_VERSION").ok())
        .unwrap_or_else(|| "0.0.0".to_string());

    println!("cargo:rustc-env=INPUT_AGENT_VERSION={version}");
}
