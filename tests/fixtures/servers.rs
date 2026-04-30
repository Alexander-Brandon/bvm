//! A plugin that offers language servers, in the folder its `folder` setting names.

use mmte::api::{LanguageServer, PluginSpec, Servers, themes_only, toml};

pub static PLUGIN: PluginSpec = PluginSpec {
    name: "servers",
    new: themes_only,
    servers: Some(servers),
    ..PluginSpec::NONE
};

fn servers(cfg: &toml::Table) -> Result<Servers, String> {
    let folder = cfg.get("folder").and_then(|v| v.as_str()).ok_or("no folder")?;
    let server = |language, command, files| LanguageServer {
        language,
        files,
        command,
        args: &[],
        roots: &["project.test"],
        config: None,
        hint: format!("get {command}"),
    };
    Ok(Servers {
        folders: vec![folder.into()],
        list: vec![
            server("toml", "mmte-test-first", &[]),
            server("toml", "mmte-test-second", &[]),
            server("c", "mmte-test-c", &[]),
            server("cpp", "mmte-test-c", &[]),
            server("svelte", "mmte-test-new", &["*.svelte", "Sveltefile"]),
        ],
    })
}
