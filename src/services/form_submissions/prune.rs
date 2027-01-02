//! Bounded keyset-chunked retention pruning for form submissions, spam quarantine rows,
//! expired ephemeral attachments, and stale unbound private uploads.

use chrono::{Duration, Utc};
use futures_util::TryStreamExt as _;
use laravel::db;
use stoke_core::store::ContentGraph;

use crate::compat::workflow::chrono_to_jiff;
use crate::models::{FormSubmission, FormSubmissionFile};
use crate::services::form_submissions::{
    FormPruneSummary, FormSubmissionError, FormSubmissionService,
};
use crate::services::form_uploads::FormUploadService;

const PRUNE_CHUNK_SIZE: u64 = 200;

impl FormSubmissionService {
    /// Prunes aged form submissions, expired spam rows, expired ephemeral email attachments, and
    /// stale unbound private upload files across all configured forms.
    pub async fn prune_retention(
        uploads: &FormUploadService,
        graph: &ContentGraph,
        dry_run: bool,
    ) -> Result<FormPruneSummary, FormSubmissionError> {
        Self::prune_retention_for_form(uploads, graph, None, dry_run).await
    }

    /// Prunes aged form submissions, optionally restricted to a single `form_handle_filter`.
    ///
    /// Uses `chunk_by_id` to bound memory and re-asserts status & cutoff predicates inside a
    /// locked transaction before deleting rows (so a spam submission rescued between chunk scan
    /// and delete is never accidentally destroyed).
    pub async fn prune_retention_for_form(
        uploads: &FormUploadService,
        graph: &ContentGraph,
        form_handle_filter: Option<&str>,
        dry_run: bool,
    ) -> Result<FormPruneSummary, FormSubmissionError> {
        let conn = db::default_connection()
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        if !conn
            .schema()
            .has_table("form_submissions")
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
        {
            return Ok(FormPruneSummary {
                table_present: false,
                ..FormPruneSummary::default()
            });
        }

        let now = Utc::now();
        let mut summary = FormPruneSummary {
            table_present: true,
            ..FormPruneSummary::default()
        };

        for (handle, form) in &graph.forms {
            if let Some(target) = form_handle_filter
                && handle != target
            {
                continue;
            }

            // 1. Prune non-spam submissions past `privacy.retention_days`.
            if let Some(days) = form.privacy.retention_days
                && days > 0
            {
                let cutoff = chrono_to_jiff(now - Duration::days(i64::from(days)))
                    .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
                let mut stream = FormSubmission::query()
                    .filter(
                        FormSubmission::form_handle.eq(handle.as_str())
                            & FormSubmission::status.ne("spam")
                            & FormSubmission::created_at.lt(cutoff),
                    )
                    .chunk_by_id(PRUNE_CHUNK_SIZE);

                while let Some(batch) = stream
                    .try_next()
                    .await
                    .map_err(|e| FormSubmissionError::Database(e.to_string()))?
                {
                    if batch.is_empty() {
                        continue;
                    }
                    if dry_run {
                        summary.submissions_deleted += batch.len() as u64;
                        continue;
                    }
                    let ids: Vec<i64> = batch.iter().map(|r| r.id).collect();
                    let handle_owned = handle.clone();
                    let (deleted_rows, stored_paths): (u64, Vec<String>) =
                        db::transaction(async move |_tx| {
                            let locked = FormSubmission::query()
                                .filter(
                                    FormSubmission::id.is_in(ids)
                                        & FormSubmission::form_handle.eq(handle_owned.as_str())
                                        & FormSubmission::status.ne("spam")
                                        & FormSubmission::created_at.lt(cutoff),
                                )
                                .lock_for_update()
                                .get()
                                .await?;
                            if locked.is_empty() {
                                return Ok((0, Vec::new()));
                            }
                            let confirmed_ids: Vec<i64> = locked.iter().map(|r| r.id).collect();
                            let files = FormSubmissionFile::query()
                                .filter(
                                    FormSubmissionFile::submission_id.is_in(confirmed_ids.clone())
                                        & FormSubmissionFile::deleted_at.is_null(),
                                )
                                .get()
                                .await?;
                            let paths: Vec<String> =
                                files.into_iter().map(|f| f.stored_path).collect();
                            let deleted_count = confirmed_ids.len() as u64;
                            let _ = FormSubmission::query()
                                .filter(FormSubmission::id.is_in(confirmed_ids))
                                .delete()
                                .await?;
                            Ok((deleted_count, paths))
                        })
                        .await
                        .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

                    summary.submissions_deleted += deleted_rows;
                    if !stored_paths.is_empty() {
                        match uploads.remove_physical_files_batch(&stored_paths).await {
                            Ok(removed) => summary.files_deleted += removed as u64,
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    count = stored_paths.len(),
                                    "failed batch-removing pruned submission upload files"
                                );
                            }
                        }
                    }
                }
            }

            // 2. Prune spam submissions past `privacy.spam_retention_days` (re-asserting `status == "spam"`).
            if form.privacy.spam_retention_days > 0 {
                let spam_cutoff = chrono_to_jiff(
                    now - Duration::days(i64::from(form.privacy.spam_retention_days)),
                )
                .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
                let mut stream = FormSubmission::query()
                    .filter(
                        FormSubmission::form_handle.eq(handle.as_str())
                            & FormSubmission::status.eq("spam")
                            & FormSubmission::created_at.lt(spam_cutoff),
                    )
                    .chunk_by_id(PRUNE_CHUNK_SIZE);

                while let Some(batch) = stream
                    .try_next()
                    .await
                    .map_err(|e| FormSubmissionError::Database(e.to_string()))?
                {
                    if batch.is_empty() {
                        continue;
                    }
                    if dry_run {
                        summary.spam_deleted += batch.len() as u64;
                        continue;
                    }
                    let ids: Vec<i64> = batch.iter().map(|r| r.id).collect();
                    let handle_owned = handle.clone();
                    let (deleted_rows, stored_paths): (u64, Vec<String>) =
                        db::transaction(async move |_tx| {
                            let locked = FormSubmission::query()
                                .filter(
                                    FormSubmission::id.is_in(ids)
                                        & FormSubmission::form_handle.eq(handle_owned.as_str())
                                        & FormSubmission::status.eq("spam")
                                        & FormSubmission::created_at.lt(spam_cutoff),
                                )
                                .lock_for_update()
                                .get()
                                .await?;
                            if locked.is_empty() {
                                return Ok((0, Vec::new()));
                            }
                            let confirmed_ids: Vec<i64> = locked.iter().map(|r| r.id).collect();
                            let files = FormSubmissionFile::query()
                                .filter(
                                    FormSubmissionFile::submission_id.is_in(confirmed_ids.clone())
                                        & FormSubmissionFile::deleted_at.is_null(),
                                )
                                .get()
                                .await?;
                            let paths: Vec<String> =
                                files.into_iter().map(|f| f.stored_path).collect();
                            let deleted_count = confirmed_ids.len() as u64;
                            let _ = FormSubmission::query()
                                .filter(
                                    FormSubmission::id.is_in(confirmed_ids)
                                        & FormSubmission::status.eq("spam"),
                                )
                                .delete()
                                .await?;
                            Ok((deleted_count, paths))
                        })
                        .await
                        .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

                    summary.spam_deleted += deleted_rows;
                    if !stored_paths.is_empty() {
                        match uploads.remove_physical_files_batch(&stored_paths).await {
                            Ok(removed) => summary.files_deleted += removed as u64,
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    count = stored_paths.len(),
                                    "failed batch-removing pruned spam upload files"
                                );
                            }
                        }
                    }
                }
            }
        }

        // 3. Sweep expired ephemeral email attachments & stale unbound private upload orphans.
        summary.ephemeral_files_deleted = uploads
            .prune_expired_ephemeral_for_form(form_handle_filter, dry_run)
            .await?;
        summary.files_deleted += uploads
            .prune_orphaned_unbound_files(form_handle_filter, dry_run)
            .await?;

        Ok(summary)
    }
}
