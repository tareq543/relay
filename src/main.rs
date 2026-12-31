#![windows_subsystem = "windows"]
mod acp;
mod acp_client;
mod cli;
mod providers;
mod proxy;
mod skills;
mod storage;
#[cfg(target_env = "gnu")]
mod webview_loader;
use providers::*;
use serde_json::{Value, json};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::WindowBuilder,
};
fn main() -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    if std::env::args().nth(1).as_deref() == Some("acp") {
        return rt.block_on(acp::run());
    }
    let events = EventLoopBuilder::<Value>::with_user_event().build();
    let icon = tao::window::Icon::from_rgba(
        include_bytes!("../assets/relay-64.rgba").to_vec(),
        64,
        64,
    )
    .ok();
    let win = WindowBuilder::new()
        .with_title("Relay")
        .with_inner_size(LogicalSize::new(910., 680.))
        .with_min_inner_size(LogicalSize::new(730., 550.))
        .with_theme(Some(tao::window::Theme::Dark))
        .with_window_icon(icon)
        .build(&events)?;
    let proxy = events.create_proxy();
    let first_navigation = std::cell::Cell::new(true);
    let mut context = wry::WebContext::new(Some(
        std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("Relay/WebView"),
    ));
    let view = wry::WebViewBuilder::new_with_web_context(&mut context)
        .with_incognito(true)
        .with_html(include_str!("ui.html"))
        .with_navigation_handler(move |url| {
            first_navigation.replace(false)
                && (url == "about:blank" || url.starts_with("data:text/html"))
        })
        .with_ipc_handler(move |msg| {
            let Ok(data) = serde_json::from_str::<Value>(msg.body()) else {
                return;
            };
            let proxy = proxy.clone();
            rt.spawn(async move {
                let result = handle(&data).await;
                let response = match result {
                    Ok(v) => json!({"value":v}),
                    Err(e) => json!({"error":format!("{e:#}")}),
                };
                let _ = proxy.send_event(json!({"id":data["id"],"response":response}));
            });
        })
        .build(&win)?;
    events.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *flow = ControlFlow::Exit,
            Event::UserEvent(v) => {
                let _ = view.evaluate_script(&format!("receive({v})"));
            }
            _ => {}
        }
    })
}
async fn handle(d: &Value) -> anyhow::Result<Value> {
    match d["action"].as_str() {
        Some("load") => {
            let free: std::collections::BTreeMap<_, _> = PROVIDERS
                .iter()
                .map(|&provider| (provider, free_models(provider)))
                .collect();
            let store = skills::load()?;
            let mut skills_value = serde_json::to_value(&store)?;
            skills_value["external"] = serde_json::to_value(&store.external)?;
            Ok(json!({
                "config": storage::load()?,
                "skills": skills_value,
                "free": free,
                "curated": PROVIDERS.iter().filter(|p| curated(p)).collect::<Vec<_>>(),
                "cli": ["OpenCode", "Antigravity"],
                "exempt": PROVIDERS.iter().filter(|p| exempt_keys(p)).collect::<Vec<_>>(),
            }))
        }
        Some("save") => {
            let config: Config = serde_json::from_value(d["config"].clone())?;
            providers::validate(&config)?;
            let skill_store = if !d["skills"].is_null() {
                let mut store: skills::SkillStore = serde_json::from_value(d["skills"].clone())?;
                skills::prepare(&mut store)?;
                Some(store)
            } else {
                None
            };
            storage::save(config)?;
            if let Some(store) = skill_store {
                skills::save(store)?;
            }
            Ok(json!(true))
        }
        Some("fetch") => {
            let provider = d["provider"].as_str().unwrap_or("");
            let mut pool: Pool = serde_json::from_value(d["pool"].clone())?;
            let refresh = d["refresh"].as_bool().unwrap_or(false);
            let ids = if refresh {
                pool.refresh(provider).await?
            } else {
                pool.fetch(provider).await?
            };
            Ok(json!(ids))
        }
        Some("opencode_accounts") => Ok(cli::opencode_status().await),
        Some("opencode_switch") => {
            cli::opencode_switch_account(d["account"].as_str().unwrap_or("")).await?;
            Ok(cli::opencode_status().await)
        }
        Some("opencode_reset") => {
            cli::opencode_reset_state()?;
            Ok(cli::opencode_status().await)
        }
        Some("antigravity_status") => Ok(cli::antigravity_status().await),
        Some("antigravity_login_start") => {
            Ok(serde_json::to_value(cli::antigravity_login_start().await?)?)
        }
        Some("antigravity_login_submit") => Ok(serde_json::to_value(
            cli::antigravity_login_submit(d["code"].as_str().unwrap_or("")).await?,
        )?),
        Some("antigravity_login_cancel") => {
            Ok(serde_json::to_value(cli::antigravity_login_cancel().await?)?)
        }
        Some("antigravity_login_open") => {
            Ok(serde_json::to_value(cli::antigravity_login_open()?)?)
        }
        _ => anyhow::bail!("Unknown command"),
    }
}
