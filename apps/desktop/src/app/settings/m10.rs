use lilia_harness::LiliaHarnessRuntime;
use nana_ui::runtime::view::{Store, StorePath};

use super::providers::custom_profile_rows;
use super::system::migration_run_row_from_record;
use crate::app::LiliaDesktopApp;
use crate::messages::M10SettingsPayload;
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, CustomProfileRow,
    SettingsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
};

impl LiliaDesktopApp {
    pub(in crate::app) fn sync_m10_settings_data(&self, store: Store<WorkbenchStore>) {
        let payload = {
            let guard = self.harness_read();
            collect_m10_settings_payload(&guard)
        };
        apply_m10_settings_payload(store, payload);
    }
}

pub(in crate::app) fn collect_m10_settings_payload(
    harness: &LiliaHarnessRuntime,
) -> M10SettingsPayload {
    let migration_runs = harness
        .list_migration_runs()
        .map(|list| list.iter().map(migration_run_row_from_record).collect())
        .unwrap_or_default();
    let active_profile_id = harness.active_profile_spec().profile_id.clone();
    let custom_profiles: Vec<CustomProfileRow> = harness
        .list_custom_profiles()
        .map(|list| custom_profile_rows(&list, &active_profile_id))
        .unwrap_or_default();
    M10SettingsPayload {
        migration_runs,
        custom_profiles,
    }
}

pub(in crate::app) fn apply_m10_settings_payload(
    store: Store<WorkbenchStore>,
    payload: M10SettingsPayload,
) {
    let settings = store.settings();
    if settings.migration_runs().get_untracked() != payload.migration_runs {
        settings.migration_runs().set(payload.migration_runs);
    }
    let conv = store.conversation();
    if conv.composer().custom_profiles().get_untracked() != payload.custom_profiles {
        conv.composer()
            .custom_profiles()
            .set(payload.custom_profiles);
    }
}
