//! Desktop/MCP composition. It reuses the real remote manager and binary transfer service.
use crate::{
    mcp::ClientGrant,
    model::{TransferOptions, TransferRecord, TransferState},
    remote::operations::{failure, now_ms, success, Admission},
    service::Service,
};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::sync::Arc;

fn transfer_result(record: &TransferRecord, offset: usize, limit: usize) -> Value {
    let verified = record.state == TransferState::Completed
        && record
            .remote_receipt
            .as_ref()
            .is_some_and(|r| r.all_verified);
    let receipt=record.remote_receipt.as_ref().map(|receipt|{
        let end=offset.saturating_add(limit).min(receipt.files.len());
        json!({"transferId":receipt.transfer_id,"manifestDigest":receipt.manifest_digest,"targetDirectory":receipt.target_directory,"totalBytes":receipt.total_bytes,"verifiedAt":receipt.verified_at,"allVerified":receipt.all_verified,"files":receipt.files.iter().skip(offset).take(limit).collect::<Vec<_>>(),"totalFiles":receipt.files.len(),"offset":offset,"nextOffset":if end<receipt.files.len(){Some(end)}else{None}})
    });
    let files: Vec<_> = record
        .manifest
        .entries
        .iter()
        .filter(|e| e.kind == crate::model::EntryKind::File)
        .collect();
    let progress:Vec<_>=files.iter().skip(offset).take(limit).map(|entry|json!({"fileId":entry.id,"relativePath":entry.relative_path,"bytes":entry.size,"confirmedChunks":record.completed_chunks.iter().filter(|c|c.file_id==entry.id).count(),"totalChunks":entry.chunk_hashes.len(),"published":record.published_files.contains(&entry.id),"verified":record.remote_receipt.as_ref().is_some_and(|r|r.files.iter().any(|f|f.file_id==entry.id&&f.hashes_match))})).collect();
    json!({"transferId":record.manifest.id,"manifestDigest":record.manifest.digest(),"state":record.state,"completedBytes":record.completed_bytes,"totalBytes":record.manifest.total_bytes,"targetDirectory":record.target_dir,"partialDirectory":record.remote_partial_directory,"remoteReceipt":receipt,"fileProgress":progress,"totalFiles":files.len(),"offset":offset,"nextOffset":if offset.saturating_add(limit)<files.len(){Some(offset+limit)}else{None},"error":record.error,"resumable":!matches!(record.state,TransferState::Completed|TransferState::Cancelled),"verified":verified})
}
fn transfer_envelope(record: &TransferRecord, offset: usize, limit: usize) -> Value {
    let mut result = success(
        transfer_result(record, offset, limit),
        if record.target_dir.is_some() {
            "remote_received"
        } else {
            "accepted"
        },
        "unverified",
    );
    match record.state {
        TransferState::Completed
            if record
                .remote_receipt
                .as_ref()
                .is_some_and(|r| r.all_verified) =>
        {
            result["completedStage"] = json!("postcondition_verified");
            result["verification"] = json!("verified");
        }
        TransferState::Completed => {
            result["status"] = json!("unknown");
            result["error"] = json!({"code":"result_unknown","message":"缺少接收端校验收据"});
            result["retryPolicy"] = json!("query_first");
        }
        TransferState::Failed => {
            result["status"] = json!("failed");
            result["error"] = json!({"code":"transfer_failed","message":record.error});
            result["retryPolicy"] = json!("query_first");
        }
        TransferState::Paused | TransferState::Waiting => {
            result["status"] = json!("unknown");
            result["error"] = json!({"code":"result_unknown","message":record.error.as_deref().unwrap_or("传输已暂停；查询接收端后再显式续传")});
            result["retryPolicy"] = json!("query_first");
        }
        TransferState::Cancelled => {
            result["status"] = json!("cancelled");
        }
        _ => {
            result["status"] = json!("running");
            result["retryPolicy"] = json!("query_first");
        }
    }
    result
}

fn transfer_authorized(
    store: &crate::storage::Store,
    grant: &ClientGrant,
    id: &str,
) -> Result<bool> {
    Ok(grant.transfer_ids.iter().any(|allowed| allowed == id)
        || store
            .get::<String>(&format!("mcp:transfer-owner:{id}"))?
            .as_deref()
            == Some(grant.client_id.as_str()))
}

pub async fn dispatch(
    service: Arc<Service>,
    tool: String,
    args: Value,
    grant: ClientGrant,
) -> Result<Value> {
    crate::mcp::schema::validate(&tool, &args).map_err(|e| anyhow::anyhow!(e))?;
    let action = tool.strip_prefix("filemaster_").context("unknown tool")?;
    if service
        .store
        .get::<bool>(&format!("mcp:revoked:{}", grant.client_id))?
        .unwrap_or(false)
        || grant.expires_at_ms <= now_ms()
    {
        return Ok(failure(&args, "permission_denied", "客户端授权已到期"));
    }
    if action == "sessions_list" {
        let mut result = service
            .remote
            .automation(action, args.clone(), &grant.client_id)
            .await?;
        if let Some(sessions) = result["result"]["sessions"].as_array_mut() {
            sessions.retain(|s| {
                s["id"]
                    .as_str()
                    .is_some_and(|id| grant.session_ids.iter().any(|allowed| allowed == id))
                    && args
                        .get("deviceId")
                        .is_none_or(|id| id == &s["peer_device_id"])
            });
        }
        return Ok(result);
    }
    if !args["sessionId"]
        .as_str()
        .is_some_and(|s| grant.session_ids.iter().any(|allowed| allowed == s))
    {
        return Ok(failure(&args, "permission_denied", "客户端未被授权此会话"));
    }
    let actor = format!("mcp-transfer:{}", grant.client_id);
    if action == "operation_get" {
        let local = service.remote.operation_ledger().get(&actor, &args)?;
        if local["operationId"].is_string() {
            return Ok(local);
        }
    }
    if !action.starts_with("file_transfer_") {
        return service
            .remote
            .automation(action, args, &grant.client_id)
            .await;
    }
    let guard_service = Arc::downgrade(&service);
    let guard_args = args.clone();
    let guard_grant = grant.clone();
    let authorization: crate::sender::TransferAuthorization = Arc::new(move || {
        let service = guard_service.upgrade().context("disconnected")?;
        anyhow::ensure!(
            guard_grant.expires_at_ms > now_ms()
                && !service
                    .store
                    .get::<bool>(&format!("mcp:revoked:{}", guard_grant.client_id))?
                    .unwrap_or(false),
            "permission_denied"
        );
        service.remote.automation_peer(&guard_args)?;
        Ok(())
    });
    let peer = match service.remote.automation_peer(&args) {
        Ok(p) => p,
        Err(e) => {
            return Ok(failure(
                &args,
                if e.to_string().contains("generation") {
                    "generation_mismatch"
                } else {
                    "disconnected"
                },
                &e.to_string(),
            ))
        }
    };
    if action != "file_transfer_start"
        && !transfer_authorized(
            &service.store,
            &grant,
            args["transferId"].as_str().context("transferId required")?,
        )?
    {
        return Ok(failure(
            &args,
            "permission_denied",
            "该传输不属于此客户端，也未获显式继承授权",
        ));
    }
    if action == "file_transfer_status" {
        let transfer_id = args["transferId"].as_str().context("transferId required")?;
        let record = match tokio::time::timeout(
            std::time::Duration::from_millis(
                args["timeoutMs"].as_u64().unwrap_or(8000).clamp(100, 30000),
            ),
            service.automation_transfer_refresh(&peer.device_id, transfer_id),
        )
        .await
        {
            Ok(result) => result?,
            Err(_) => {
                let mut value = failure(&args, "timeout", "状态读取超时；不会重发传输");
                value["status"] = json!("unknown");
                value["retryPolicy"] = json!("query_first");
                return Ok(service.remote.operation_ledger().observe(&args, value));
            }
        };
        let result = transfer_envelope(
            &record,
            args["offset"].as_u64().unwrap_or(0) as usize,
            args["limit"].as_u64().unwrap_or(100).clamp(1, 1000) as usize,
        );
        return Ok(service.remote.operation_ledger().observe(&args, result));
    }
    let initial = match service
        .remote
        .operation_ledger()
        .begin(&actor, action, &args)?
    {
        Admission::Existing(value) => return Ok(value),
        Admission::New(v) => v,
    };
    let task_service = service.clone();
    let action = action.to_string();
    let arguments = args.clone();
    let accepted = initial.clone();
    let task = tokio::spawn(async move {
        let outcome:Result<TransferRecord>=async {
            // Session and authorization are checked again after admission, before work starts.
            authorization()?;
            task_service.remote.automation_peer(&arguments)?;
            anyhow::ensure!(grant.expires_at_ms>now_ms(),"permission_denied");
            match action.as_str(){
                "file_transfer_start"=>{
                    let paths:Vec<String>=serde_json::from_value(arguments["paths"].clone())?;
                    let options:TransferOptions=serde_json::from_value(json!({"targetDirectory":arguments.get("targetDirectory"),"conflictPolicy":arguments.get("conflictPolicy").unwrap_or(&json!("error")),"expectedPreviousHashes":arguments.get("expectedPreviousHashes").unwrap_or(&json!({})),"strictResume":true}))?;
                    // An absent target uses only the receiver's configured receiving directory.
                    if let Some(target)=&options.target_directory {anyhow::ensure!(grant.remote_roots.iter().any(|root|remote_path_within(target,root)),"permission_denied: target outside granted roots");}
                    task_service.automation_transfer_start_checked(&peer.device_id,paths,grant.local_roots.clone(),options,authorization.clone()).await
                }
                "file_transfer_resume"=>{
                    let old=task_service.automation_transfer_status(&peer.device_id,arguments["transferId"].as_str().context("transferId required")?)?;
                    if let Some(target)=&old.options.target_directory {anyhow::ensure!(grant.remote_roots.iter().any(|root|remote_path_within(target,root)),"permission_denied: original target outside current grant");}
                    task_service.automation_transfer_resume_checked(&peer.device_id,arguments["transferId"].as_str().context("transferId required")?,arguments["manifestDigest"].as_str().context("manifestDigest required")?,grant.local_roots.clone(),authorization.clone()).await
                },
                "file_transfer_cancel"=>task_service.automation_transfer_cancel(&peer.device_id,arguments["transferId"].as_str().context("transferId required")?).await,
                _=>anyhow::bail!("unsupported transfer operation")
            }
        }.await;
        match outcome {
            Ok(record) => {
                if action == "file_transfer_start" {
                    task_service.store.put(
                        &format!("mcp:transfer-owner:{}", record.manifest.id),
                        &grant.client_id,
                    )?;
                }
                let result = task_service.remote.operation_ledger().complete(
                    &actor,
                    &arguments,
                    accepted.clone(),
                    transfer_envelope(&record, 0, 100),
                )?;
                if !matches!(
                    record.state,
                    TransferState::Completed
                        | TransferState::Failed
                        | TransferState::Cancelled
                        | TransferState::Paused
                        | TransferState::Waiting
                ) {
                    let monitor = Arc::downgrade(&task_service);
                    let transfer_id = record.manifest.id.clone();
                    tokio::spawn(async move {
                        loop {
                            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                            let Some(monitor) = monitor.upgrade() else {
                                break;
                            };
                            let Ok(record) =
                                monitor.automation_transfer_status(&peer.device_id, &transfer_id)
                            else {
                                break;
                            };
                            if matches!(
                                record.state,
                                TransferState::Completed
                                    | TransferState::Failed
                                    | TransferState::Cancelled
                                    | TransferState::Paused
                                    | TransferState::Waiting
                            ) {
                                let _ = monitor.remote.operation_ledger().complete(
                                    &actor,
                                    &arguments,
                                    accepted,
                                    transfer_envelope(&record, 0, 100),
                                );
                                break;
                            }
                        }
                    });
                }
                Ok(result)
            }
            Err(e) => {
                let text = e.to_string();
                let code = if text.contains("permission_denied") {
                    "permission_denied"
                } else if text.contains("hash") {
                    "hash_mismatch"
                } else if text.contains("path") {
                    "path_conflict"
                } else {
                    "invalid_argument"
                };
                task_service.remote.operation_ledger().complete(
                    &actor,
                    &arguments,
                    accepted,
                    failure(&arguments, code, &text),
                )
            }
        }
    });
    match tokio::time::timeout(
        std::time::Duration::from_millis(
            args["timeoutMs"].as_u64().unwrap_or(8000).clamp(100, 30000),
        ),
        task,
    )
    .await
    {
        Ok(Ok(result)) => result,
        _ => Ok(initial),
    }
}
// Receiver performs the authoritative native-path and reparse-point checks.
// This check narrows a client's remote grant before any network request is made.
fn remote_path_within(path: &str, root: &str) -> bool {
    let normalize = |v: &str| v.replace('\\', "/").trim_end_matches('/').to_string();
    let path = normalize(path);
    let root = normalize(root);
    if root.is_empty() || path.split('/').any(|p| p == ".." || p == ".") {
        return false;
    }
    // Windows is case insensitive by default; conservative exact-case matching
    // here also works on case-sensitive volumes and never expands authority.
    path == root
        || path
            .strip_prefix(&root)
            .is_some_and(|suffix| suffix.starts_with('/'))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_scope_has_a_component_boundary() {
        assert!(remote_path_within("C:\\Inbox\\a", "C:\\Inbox"));
        assert!(!remote_path_within("C:\\InboxOther", "C:\\Inbox"));
        assert!(!remote_path_within("C:\\Inbox\\..\\x", "C:\\Inbox"));
    }
}

#[cfg(test)]
mod authorization_tests {
    use super::*;
    #[test]
    fn transfer_access_requires_ownership_or_explicit_inheritance() {
        let temp = tempfile::tempdir().unwrap();
        let service = Service::new(temp.path()).unwrap();
        let mut grant = ClientGrant {
            client_id: "new".into(),
            label: "test".into(),
            session_ids: vec!["s".into()],
            tool_names: vec![],
            local_roots: vec![],
            remote_roots: vec![],
            transfer_ids: vec![],
            expires_at_ms: now_ms() + 60000,
        };
        service
            .store
            .put("mcp:transfer-owner:old", &"previous")
            .unwrap();
        assert!(!transfer_authorized(&service.store, &grant, "old").unwrap());
        service.store.put("mcp:transfer-owner:own", &"new").unwrap();
        assert!(transfer_authorized(&service.store, &grant, "own").unwrap());
        grant.transfer_ids.push("old".into());
        assert!(transfer_authorized(&service.store, &grant, "old").unwrap());
        assert!(!transfer_authorized(&service.store, &grant, "unrelated").unwrap());
    }
}
