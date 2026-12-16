use std::borrow::Borrow;

use async_lsp::lsp_types::Url;

use super::DiagnosticRegistryInner;

impl DiagnosticRegistryInner {
    pub async fn mark_clean_open(&self, uri: Url) {
        let epoch = self.next_disk_epoch();
        self.clean_open_uris.write().await.insert(uri, epoch);
        self.trigger_refresh();
    }

    pub async fn mark_dirty(&self, uri: &Url, clear_protoc_items: bool) {
        self.clean_open_uris.write().await.remove(uri);

        if !clear_protoc_items {
            return;
        }

        if let Some(entry) = self.cache.write().await.get_mut(uri)
            && !entry.protoc.items.is_empty()
        {
            entry.protoc.items.clear();
            entry.report_version = entry.report_version.wrapping_add(1);
        }
    }

    pub async fn mark_closed(&self, uri: &Url) {
        let closed_not_clean = self.clean_open_uris.write().await.remove(uri).is_none();

        if closed_not_clean {
            self.cache.write().await.remove(uri);
        }
    }

    pub async fn remove_uris<U: Borrow<Url>>(&self, targets: &[U]) {
        if targets.is_empty() {
            return;
        }

        let mut removed_any = false;

        let mut is_deleted = |uri: &Url| {
            let matched = targets.iter().map(Borrow::borrow).any(|target| {
                if uri == target {
                    return true;
                }

                if uri.scheme() != target.scheme() || uri.authority() != target.authority() {
                    return false;
                }

                let target_path = target.path().trim_end_matches('/');
                uri.path()
                    .strip_prefix(target_path)
                    .is_some_and(|rest| rest.starts_with('/'))
            });

            if matched {
                removed_any = true;
            }

            matched
        };

        self.clean_open_uris
            .write()
            .await
            .retain(|uri, _| !is_deleted(uri));
        self.cache.write().await.retain(|uri, _| !is_deleted(uri));

        if removed_any {
            self.trigger_refresh();
        }
    }

    pub async fn bump_clean_epochs<U: Borrow<Url>>(&self, targets: &[U]) {
        if targets.is_empty() {
            return;
        }

        let mut bumped_any = false;

        {
            let mut clean = self.clean_open_uris.write().await;
            for target in targets {
                if let Some(epoch) = clean.get_mut(target.borrow()) {
                    *epoch = self.next_disk_epoch();
                    bumped_any = true;
                }
            }
        }

        if bumped_any {
            self.trigger_refresh();
        }
    }

    pub async fn invalidate_clean_open_epochs(&self) {
        let mut invalidated_any = false;

        {
            for epoch in self.clean_open_uris.write().await.values_mut() {
                *epoch = self.next_disk_epoch();
                invalidated_any = true;
            }
        }

        if invalidated_any {
            self.trigger_refresh();
        }
    }
}
