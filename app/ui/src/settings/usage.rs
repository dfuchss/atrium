//! Resource usage tab: memory and CPU of each loaded account, with the actions that free memory.

use std::cmp::Reverse;
use std::time::Duration;

use leptos::prelude::*;
use protocol::{AccountUsage, Snapshot, UiCommand};
use uuid::Uuid;

use crate::commands::{send_command, update_settings};
use crate::glyphs::ICON_RELOAD;
use crate::widgets::{Icon, Row, account_by_id, account_icon, number_options};
use crate::{demo, query, tauri};

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// Limits offered for the memory warning, in GB.
const WARNING_GB: [u32; 4] = [1, 2, 3, 4];
const MEBIBYTE: u64 = 1 << 20;
const GIBIBYTE: u64 = 1 << 30;

/// The usage of the loaded accounts, highest memory first; None until the first answer.
type Usages = RwSignal<Option<Vec<AccountUsage>>>;

#[component]
pub(super) fn UsageTab(snapshot: ReadSignal<Snapshot>) -> impl IntoView {
    let usages: Usages = RwSignal::new(None);
    refresh(snapshot, usages);
    if let Ok(timer) = set_interval_with_handle(move || refresh(snapshot, usages), REFRESH_INTERVAL)
    {
        on_cleanup(move || timer.clear());
    }
    let ids = Memo::new(move |_| {
        usages.with(|usages| {
            usages
                .iter()
                .flatten()
                .map(|usage| usage.account)
                .collect::<Vec<_>>()
        })
    });
    let is_empty = move || usages.with(|usages| usages.as_ref().is_some_and(Vec::is_empty));
    view! {
        <h2>"Resource usage"</h2>
        <WarningRow snapshot=snapshot />
        <p class="note">"Loaded accounts only: sleeping accounts use no memory. CPU is the share of the whole computer. Growth counts from about a minute after an account was loaded."</p>
        <section class="list">
            <For each=move || ids.get() key=|id| *id children=move |id| view! { <UsageRow snapshot=snapshot usages=usages id=id /> } />
            <Show when=is_empty>
                <p class="empty">"No values available."</p>
            </Show>
        </section>
    }
}

/// The limit of the memory warning.
#[component]
fn WarningRow(snapshot: ReadSignal<Snapshot>) -> impl IntoView {
    let limit = move || snapshot.with(|snapshot| snapshot.settings.memory_warning_gb);
    view! {
        <div class="form">
            <Row label="Warn when an account uses more than" hint="Checked every minute. The warning offers to reload the account.">
                <select prop:value=move || limit().map_or_default(|gigabytes| gigabytes.to_string())
                    on:change=move |event| { let limit = event_target_value(&event).parse::<u32>().ok(); update_settings(snapshot, |settings| settings.memory_warning_gb = limit) }>
                    <option value="">"Off"</option>
                    {move || number_options(&WARNING_GB, limit(), |gigabytes| format!("{gigabytes} GB"))}
                </select>
            </Row>
        </div>
    }
}

/// Fetches the values into `usages`; after a failed call the last ones stay.
fn refresh(snapshot: ReadSignal<Snapshot>, usages: Usages) {
    if !query::use_tauri() {
        store(usages, Some(snapshot.with_untracked(demo::demo_usage)));
        return;
    }
    leptos::task::spawn_local(async move {
        store(usages, tauri::get_resource_usage().await);
    });
}

/// Does nothing if the tab was closed meanwhile.
fn store(usages: Usages, answer: Option<Vec<AccountUsage>>) {
    usages.try_update(|usages| match answer {
        Some(mut list) => {
            list.sort_by_key(|usage| Reverse(usage.memory));
            *usages = Some(list);
        }
        None => {
            usages.get_or_insert_default();
        }
    });
}

#[component]
fn UsageRow(snapshot: ReadSignal<Snapshot>, usages: Usages, id: Uuid) -> impl IntoView {
    let account = account_by_id(snapshot, id);
    let usage = Memo::new(move |_| {
        usages.with(|usages| {
            usages
                .iter()
                .flatten()
                .find(|usage| usage.account == id)
                .cloned()
        })
    });
    let is_active = move || snapshot.with(|snapshot| snapshot.active == Some(id));
    view! {
        <div class="row">
            {move || account.get().map(|account| view! {
                {account_icon(&account, true)}
                <span class="names"><strong>{account.service_name}</strong><span class="sub">{account.settings.label}</span></span>
            })}
            {move || usage.get().map(|usage| view! {
                <UsageValue value=format_memory(usage.memory) label="Memory" />
                <UsageValue value=format!("{:.1} %", usage.cpu_percent) label="CPU" />
                <UsageValue value=format_growth(usage.growth) label="Growth" />
                <UsageValue value=format_memory(usage.peak) label="Peak" />
            })}
            <button class="btn small icon-btn" title="Reload" on:click=move |_| send_command(UiCommand::Reload { account: id })><Icon svg=ICON_RELOAD /></button>
            <button class="btn small" title="Unload the view to save memory; not possible for the account on screen" disabled=is_active on:click=move |_| send_command(UiCommand::Hibernate { account: id })>"Sleep now"</button>
        </div>
    }
}

#[component]
fn UsageValue(value: String, label: &'static str) -> impl IntoView {
    view! { <span class="names"><span>{value}</span><span class="sub">{label}</span></span> }
}

/// "612 MB", from 1 GB on "1.2 GB" (in powers of 1024, like the system's task manager).
fn format_memory(bytes: u64) -> String {
    if bytes < GIBIBYTE {
        return format!("{} MB", bytes / MEBIBYTE);
    }
    let tenths = bytes / (GIBIBYTE / 10);
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

/// The change with its sign, a dash while it is not known yet.
fn format_growth(growth: Option<i64>) -> String {
    let Some(growth) = growth else {
        return "\u{2013}".into();
    };
    let sign = match growth.unsigned_abs() < MEBIBYTE {
        true => "",
        false if growth < 0 => "\u{2212}",
        false => "+",
    };
    format!("{sign}{}", format_memory(growth.unsigned_abs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_shown_in_megabytes_or_gigabytes() {
        assert_eq!(format_memory(612 * MEBIBYTE), "612 MB");
        assert_eq!(format_memory(GIBIBYTE), "1.0 GB");
        assert_eq!(format_memory(GIBIBYTE * 5 / 2), "2.5 GB");
    }

    #[test]
    fn growth_shows_its_direction() {
        assert_eq!(format_growth(None), "\u{2013}");
        assert_eq!(format_growth(Some(1)), "0 MB");
        assert_eq!(format_growth(Some(45 << 20)), "+45 MB");
        assert_eq!(format_growth(Some(-(12 << 20))), "\u{2212}12 MB");
    }
}
