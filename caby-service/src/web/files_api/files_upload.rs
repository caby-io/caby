use crate::{
    config::Config,
    event::{send, Event, Sender},
    files::{has_ext, merge_dir, ops::FileConflictStrategy, CABY_SHARE_SPEC_EXT},
    jsend::JSendBuilder,
    upload::{
        decode_upload_token, generate_upload_token, get_file_digest_size,
        manifest::{self, ManifestEntryType, UploadManifest},
        UploadToken, UploadTokenPayload,
    },
    web::{
        extractors::{RequireAccount, WritableSpace},
        headers::{get_required_header, HEADER_CABY_CHUNK_INDEX, HEADER_CABY_UPLOAD_TOKEN},
        upload::*,
    },
};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::TryStreamExt;
use jiff::Timestamp;
use path_clean::PathClean;
use serde::{Deserialize, Serialize};
use std::{
    hash::Hasher,
    io::{self},
    os::unix::fs::MetadataExt,
    path::{Component, Path as FsPath, PathBuf},
};
use tokio::{
    fs::{self, remove_file, OpenOptions},
    io::AsyncReadExt,
};
use tokio_util::io::StreamReader;
use tracing::error;

#[derive(Deserialize, Debug)]
pub struct RegisterUploadRequest {
    pub base_path: String,
    pub entries: Vec<UploadEntry>,
    pub conflict_strategy: FileConflictStrategy,
}

#[derive(Serialize)]
struct RegisterUploadResponse {
    pub id: String,
    pub chunk_size: u64,
    pub token: UploadToken,
}

// rejects absolute paths and any path that escapes its root via `..` after cleaning
fn is_safe_relative_path(p: &str) -> bool {
    let cleaned = PathBuf::from(p).clean();
    if cleaned.is_absolute() {
        return false;
    }
    !matches!(cleaned.components().next(), Some(Component::ParentDir))
}

fn resolve_chunk_path(files_dir: &FsPath, file_path: &str) -> Option<PathBuf> {
    if !is_safe_relative_path(file_path) {
        return None;
    }
    Some(files_dir.join(PathBuf::from(file_path).clean()))
}

// todo: return error on empty entries
pub async fn handle_register_upload(
    cfg: State<Config>,
    WritableSpace(space): WritableSpace,
    _: RequireAccount,
    Json(req): Json<RegisterUploadRequest>,
) -> Response {
    // basic validation
    // todo: improve
    if !is_safe_relative_path(&req.base_path) {
        return JSendBuilder::new()
            .fail(format!("invalid base_path: {}", req.base_path))
            .into_response();
    }
    for entry in &req.entries {
        if !is_safe_relative_path(&entry.name) {
            return JSendBuilder::new()
                .fail(format!("invalid entry name: {}", entry.name))
                .into_response();
        }
    }

    // Generate an ID for this request
    let id = xid::new();
    let upload_dir = space.uploads.join(id.to_string());

    // create the upload dir
    if let Err(err) = fs::create_dir_all(upload_dir.join("files")).await {
        error!("could not create upload dir: {:#}", err);
        return JSendBuilder::new().internal_error().into_response();
    }

    let total_size: u64 = req
        .entries
        .iter()
        .filter(|e| matches!(e.entry_type, UploadEntryType::File))
        .map(|e| e.size.unwrap_or(0))
        .sum();

    let token_payload = UploadTokenPayload {
        id: id.to_string(),
        issued_at_unix: Timestamp::now().as_second(),
        base_path: req.base_path,
        chunk_size: MAX_CHUNK_SIZE,
        total_size,
    };

    let token = match generate_upload_token(&cfg, token_payload) {
        Ok(t) => t,
        Err(err) => {
            error!("could not generate upload token: {:#}", err);
            return JSendBuilder::new().internal_error().into_response();
        }
    };

    let manifest = UploadManifest {
        token: token.clone(),
        entries: req.entries.into_iter().map(Into::into).collect(),
    };
    if let Err(err) = manifest::write(&upload_dir, &manifest).await {
        error!("could not write upload manifest: {:#}", err);
        return JSendBuilder::new().internal_error().into_response();
    }

    JSendBuilder::new()
        .success(RegisterUploadResponse {
            id: id.to_string(),
            chunk_size: MAX_CHUNK_SIZE,
            token,
        })
        .into_response()
}

#[derive(Deserialize)]
pub struct UploadChunkParams {
    pub id: String,
    pub file_path: String,
}

pub async fn handle_upload_chunk(
    cfg: State<Config>,
    WritableSpace(space): WritableSpace,
    _: RequireAccount,
    headers: HeaderMap,
    path_params: Path<UploadChunkParams>,
    body: Body,
) -> Response {
    let resp = JSendBuilder::new();

    // parse the upload token
    let upload_token_str = match get_required_header(&headers, &HEADER_CABY_UPLOAD_TOKEN) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };

    let upload_token_payload = match decode_upload_token(&cfg, &upload_token_str) {
        Ok(p) => p,
        Err(err) => {
            error!("could not decode upload token: {:#}", err);
            return resp.internal_error().into_response();
        }
    };

    if upload_token_payload.is_expired() {
        return resp
            .status_code(StatusCode::UNAUTHORIZED)
            .fail("upload token expired")
            .into_response();
    }

    // note: this should enable async chunk upload eventually
    // determine the chunk index
    let chunk_index_str = match get_required_header(&headers, &HEADER_CABY_CHUNK_INDEX) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let Ok(chunk_index) = chunk_index_str.parse::<u64>() else {
        return resp.fail("chunk index must be a number").into_response();
    };

    // todo: check optional hash header for this chunk

    // todo: check content length header against the chunk size

    // check that the file is registered to this token
    if path_params.id != upload_token_payload.id {
        return resp
            .status_code(StatusCode::UNAUTHORIZED)
            .fail("token/request upload id mismatch")
            .into_response();
    }

    let files_dir = space.uploads.join(&path_params.id).join("files");
    let Some(full_path) = resolve_chunk_path(&files_dir, &path_params.file_path) else {
        return resp
            .status_code(StatusCode::BAD_REQUEST)
            .fail("invalid file path")
            .into_response();
    };

    // ensure the parent dir exists
    let parent_path = match full_path.parent() {
        Some(p) => p,
        None => {
            return resp
                .error("could not determine parent path")
                .into_response()
        }
    };
    if let Err(err) = fs::create_dir_all(parent_path).await {
        error!("could not create parent path for upload: {:#}", err);
        return resp.error("could not create parent path").into_response();
    };

    let mut file = match OpenOptions::new()
        .write(true)
        .append(true)
        .create(true)
        .open(&full_path)
        .await
    {
        Ok(f) => f,
        Err(err) => {
            error!("could not open upload file for writing: {:#}", err);
            return resp.error("couldn't open file for writing").into_response();
        }
    };

    // todo: move to fn
    let mut limited_body_stream =
        StreamReader::new(body.into_data_stream().map_err(io::Error::other))
            .take((upload_token_payload.chunk_size + 1));

    let bytes_written = match tokio::io::copy(&mut limited_body_stream, &mut file).await {
        Ok(b) => b,
        Err(err) => {
            error!("could not write chunk: {:#}", err);
            return resp.error("could not write chunk").into_response();
        }
    };

    if bytes_written > upload_token_payload.chunk_size {
        // note: this resets the process until we save individual chunks
        if let Err(err) = remove_file(&full_path).await {
            error!("could not delete oversized file: {:#}", err);
        }

        return resp
            .status_code(StatusCode::PAYLOAD_TOO_LARGE)
            .fail("bytes received exceeded negotiated size")
            .into_response();
    }

    // todo: this is a temporary hack to prevent a malicious user from blowing up the drive
    let file_size = match file.metadata().await {
        Ok(m) => m.size(),
        Err(err) => {
            error!("could not stat upload file: {:#}", err);
            return resp.internal_error().into_response();
        }
    };
    if file_size > upload_token_payload.total_size {
        if let Err(err) = remove_file(&full_path).await {
            error!("could not delete oversized file: {:#}", err);
        }
        return resp
            .status_code(StatusCode::PAYLOAD_TOO_LARGE)
            .fail("file exceeds total upload size")
            .into_response();
    }

    resp.success("ok")
        .status_code(StatusCode::CREATED)
        .into_response()
}

#[derive(Deserialize)]
pub struct UpdateFileRequest {
    size: Option<u64>,
    is_complete: Option<bool>,
    xxh_digest: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateUploadParams {
    pub id: String,
    pub file_path: Option<String>,
}

// todo: actually store this data somewhere
// this handler is for updating file metadata such as the hash or whether the file is complete
pub async fn handle_update_upload(
    cfg: State<Config>,
    WritableSpace(space): WritableSpace,
    _: RequireAccount,
    headers: HeaderMap,
    path_params: Path<UpdateUploadParams>,
    Json(body): Json<UpdateFileRequest>,
) -> Response {
    let resp = JSendBuilder::new();

    let rel_path = path_params
        .file_path
        .clone()
        .map_or(PathBuf::from(""), PathBuf::from);

    // parse the upload token
    let upload_token_str = match get_required_header(&headers, &HEADER_CABY_UPLOAD_TOKEN) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };

    let upload_token_payload = match decode_upload_token(&cfg, &upload_token_str) {
        Ok(p) => p,
        Err(err) => {
            error!("could not decode upload token: {:#}", err);
            return resp.internal_error().into_response();
        }
    };

    if upload_token_payload.is_expired() {
        return resp
            .status_code(StatusCode::UNAUTHORIZED)
            .fail("upload token expired")
            .into_response();
    }

    // let id_path = PathBuf::from(path_params.id.clone());
    // let file_path = PathBuf::from(path_params.file_path.unwrap().clone());

    if path_params.id != upload_token_payload.id {
        return resp
            .status_code(StatusCode::UNAUTHORIZED)
            .fail("token/request upload id mismatch")
            .into_response();
    }

    let upload_dir = space.uploads.join(&path_params.id);

    let manifest = match manifest::read(&upload_dir).await {
        Ok(m) => m,
        Err(err) => {
            error!("could not read upload manifest: {:#}", err);
            return resp.internal_error().into_response();
        }
    };

    // Check that the file was registered in the manifest
    let in_manifest = manifest
        .entries
        .iter()
        .any(|e| e.entry_type == ManifestEntryType::File && PathBuf::from(&e.name) == rel_path);
    if !in_manifest {
        return resp
            .fail("requested file is not a part of this upload token")
            .into_response();
    }

    // for now we require all three values in every request to this endpoint
    let Some(body_size) = body.size else {
        return resp.fail("missing file size").into_response();
    };
    let Some(body_is_complete) = body.is_complete else {
        return resp.fail("missing completion status").into_response();
    };
    let Some(body_digest) = body.xxh_digest else {
        return resp.fail("missing xxh digest").into_response();
    };

    if !body_is_complete {
        return resp
            .status_code(StatusCode::UNPROCESSABLE_ENTITY)
            .fail("is_complete required to be true")
            .into_response();
    }

    let full_path = upload_dir.join("files").join(&rel_path);
    let (disk_digest, disk_size) = match get_file_digest_size(full_path).await {
        Ok(d) => d,
        Err(err) => {
            error!("could not get file digest/size: {:#}", err);
            return resp.internal_error().into_response();
        }
    };

    if disk_digest != body_digest {
        return resp.fail("digest mismatch").into_response();
    }
    if disk_size != body_size {
        return resp.fail("size mismatch").into_response();
    }

    // note: this doesn't actually do anything
    // this should, eventually, compile the chunk files to indicate that the upload is complete
    resp.success("file marked as completed")
        .status_code(StatusCode::OK)
        .into_response()
}

#[derive(Deserialize)]
pub struct PublishUploadParams {
    pub id: String,
}

pub async fn handle_publish_upload(
    cfg: State<Config>,
    State(events_tx): State<Sender>,
    WritableSpace(space): WritableSpace,
    RequireAccount(account): RequireAccount,
    headers: HeaderMap,
    path_params: Path<PublishUploadParams>,
) -> Response {
    let resp = JSendBuilder::new();

    // parse the upload token
    let upload_token_str = match get_required_header(&headers, &HEADER_CABY_UPLOAD_TOKEN) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };

    let upload_token_payload = match decode_upload_token(&cfg, &upload_token_str) {
        Ok(p) => p,
        Err(err) => {
            error!("could not decode upload token: {:#}", err);
            return resp.internal_error().into_response();
        }
    };

    if upload_token_payload.is_expired() {
        return resp
            .status_code(StatusCode::UNAUTHORIZED)
            .fail("upload token expired")
            .into_response();
    }

    // let id_path = PathBuf::from(path_params.id);

    if path_params.id != upload_token_payload.id {
        return resp
            .status_code(StatusCode::UNAUTHORIZED)
            .fail("token/request upload id mismatch")
            .into_response();
    }

    // todo: check that all the files are complete
    let live_base = space.live.join(&upload_token_payload.base_path);
    let upload_path = space.uploads.join(&path_params.id);

    let manifest = match manifest::read(&upload_path).await {
        Ok(m) => m,
        Err(err) => {
            error!("could not read upload manifest: {:#}", err);
            return resp.internal_error().into_response();
        }
    };

    let base = PathBuf::from(&upload_token_payload.base_path);
    let mut spec_events = vec![];
    for entry in &manifest.entries {
        if entry.entry_type != ManifestEntryType::File {
            continue;
        }
        let rel = base.join(&entry.name);
        if !has_ext(&rel, CABY_SHARE_SPEC_EXT) {
            continue;
        }
        let event = match fs::try_exists(space.live.join(&rel)).await.unwrap_or(false) {
            true => Event::from_modify(space.name.clone(), rel),
            false => Event::from_create(space.name.clone(), rel),
        };
        spec_events.push(event.by(account.name.as_str()));
    }

    let mut top_level: Vec<&str> = manifest
        .entries
        .iter()
        .filter_map(|entry| match FsPath::new(&entry.name).components().next() {
            Some(Component::Normal(name)) => name.to_str(),
            _ => None,
        })
        .collect();
    top_level.sort_unstable();
    top_level.dedup();

    let mut entry_events = vec![];
    for name in top_level {
        let rel = base.join(name);
        if has_ext(&rel, CABY_SHARE_SPEC_EXT) {
            continue;
        }
        let event = match fs::try_exists(space.live.join(&rel)).await.unwrap_or(false) {
            true => Event::from_modify(space.name.clone(), rel),
            false => Event::from_create(space.name.clone(), rel),
        };
        entry_events.push(event.by(account.name.as_str()));
    }

    if let Err(err) = merge_dir(&upload_path.join("files"), &live_base).await {
        error!("could not publish upload: {:#}", err);
        return resp.internal_error().into_response();
    }

    for event in spec_events.into_iter().chain(entry_events) {
        send(&events_tx, event).await;
    }

    // clean up the manifest and now-empty upload dir
    if let Err(err) = fs::remove_dir_all(&upload_path).await {
        error!("could not remove upload dir: {:#}", err);
        return resp.internal_error().into_response();
    }

    resp.status_code(StatusCode::CREATED)
        .success("created")
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES_DIR: &str = "/caby/spaces/rocinante/uploads/upl0ad/files";

    #[test]
    fn chunk_path_rejects_traversal() {
        for path in [
            "..",
            "../manifest",
            "../../../../../users/naomi/session_forged",
            "logs/../../manifest",
            "./../manifest",
        ] {
            assert_eq!(resolve_chunk_path(FsPath::new(FILES_DIR), path), None);
        }
    }

    #[test]
    fn chunk_path_rejects_absolute_paths() {
        for path in ["/", "/etc/passwd", "//etc/passwd", "/../etc/passwd"] {
            assert_eq!(resolve_chunk_path(FsPath::new(FILES_DIR), path), None);
        }
    }

    #[test]
    fn chunk_path_stays_inside_files_dir() {
        for (path, expected) in [
            ("log.txt", "log.txt"),
            ("logs/2350/log.txt", "logs/2350/log.txt"),
            ("logs/../log.txt", "log.txt"),
            ("..log.txt", "..log.txt"),
        ] {
            assert_eq!(
                resolve_chunk_path(FsPath::new(FILES_DIR), path),
                Some(FsPath::new(FILES_DIR).join(expected))
            );
        }
    }
}
