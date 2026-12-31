//! 选号后的聊天附件和生图参考图处理，共享格式校验与账号级文件缓存。

use super::AccountDispatcher;
use crate::account::store::AccountRow;
use crate::core::message::Attachment;
use crate::error::GatewayError;
use crate::raycast::client::RaycastClient;
use crate::raycast::wire::{RaycastAttachment, RaycastChatRequest};
use crate::statistics::CallContext;

/// 生图参考图的 Vision 日志上下文。
pub(crate) struct ReferenceVisionLog<'a> {
    pub request_id: &'a str,
    pub requested_model: &'a str,
    pub upstream_model: &'a str,
}

/// 生图参考图上传的调用上下文:绑定传输客户端、目标账号/会话与格式白名单。
/// `account` 传可变借用:若上传触发 401 续期,新 `access_token` 原地写回,
/// 供同一轮后续图片上传与 `generate_image` 复用。
pub(crate) struct ReferenceUpload<'a> {
    pub client: &'a RaycastClient,
    pub account: &'a mut AccountRow,
    pub device_id: &'a str,
    pub thread_id: &'a str,
    /// 目标模型接受的媒体类型(abilities.vision.formats)。
    pub image_formats: &'a [String],
}

/// 单张参考图上传结果:带回上游 fileId 与内联字节/格式,供调用方在账号
/// 真正发出请求后再记 Vision 日志(避免换号重试残留失败账号的日志行)。
pub(crate) struct UploadedReference {
    pub id: String,
    pub media_type: String,
    pub data: Vec<u8>,
    pub cache_hit: bool,
}

async fn prepare(
    client: &RaycastClient,
    attachment: Attachment,
    image_formats: &[String],
) -> Result<(String, Vec<u8>), GatewayError> {
    let attachment = match attachment {
        Attachment::Remote { url } => {
            let clients = client.fetch_clients(crate::proxies::Transport::Got)?;
            crate::core::attachment::fetch_url(&clients, &url)
                .await
                .ok_or_else(|| GatewayError::BadRequest("远程图片下载失败".into()))?
        }
        inline => inline,
    };
    let Attachment::Inline { media_type, data } = attachment else {
        return Err(GatewayError::BadRequest("图片内容无效".into()));
    };
    if !image_formats.contains(&media_type) {
        return Err(GatewayError::BadRequest("模型不支持该图片格式".into()));
    }
    Ok((media_type, data))
}

impl AccountDispatcher {
    /// 生图参考图上传(图生图工作台):按账号出口解析远程图片,走与 chat
    /// 附件完全相同的 `ai/files` 注册 + 预签名 PUT 流程和 fileId 缓存。
    /// 返回上游文件 id 及图片内容,由调用方在选定账号真正发起请求时落盘
    /// Vision 日志。若 401 续期成功,新 `access_token` 原地写回 `upload.account`。
    /// 续期失败或遇到账号致命错误(402/403)时摘号清缓存。
    pub(crate) async fn upload_image(
        &self,
        upload: ReferenceUpload<'_>,
        attachment: &Attachment,
    ) -> Result<UploadedReference, GatewayError> {
        let ReferenceUpload {
            client,
            account,
            device_id,
            thread_id,
            image_formats,
        } = upload;
        let (media_type, data) = prepare(client, attachment.clone(), image_formats).await?;
        let content_hash = crate::raycast::builder::inline_identity(&data);
        // 缓存命中:同账号同会话的同一张图,零上传直接引用(真客户端每轮只
        // 回放 fileId 的行为)。
        let (id, fresh) = if let Some(cache) = &self.file_cache
            && let Some(id) = cache.get(&account.email, thread_id, &content_hash)
        {
            crate::trace_info!(
                "dispatcher",
                "{} -> imagegen reference cache hit file={} bytes={}",
                account.email,
                id,
                data.len()
            );
            (id, false)
        } else {
            // 401 续期对齐 send_chat:过期 token 原地换新并写回 account,
            // 供后续参考图与 generate_image 复用;不可恢复则摘号清缓存。
            let filename = crate::core::attachment::upload_filename(&media_type, &data);
            let mut id = client
                .upload_file(
                    &account.access_token,
                    device_id,
                    thread_id,
                    &filename,
                    &media_type,
                    &data,
                )
                .await;
            if let Err(GatewayError::TokenInvalid { .. }) = &id {
                match self.renew_account(account).await {
                    Ok(()) => {
                        let client = client.for_account(account)?;
                        id = client
                            .upload_file(
                                &account.access_token,
                                device_id,
                                thread_id,
                                &filename,
                                &media_type,
                                &data,
                            )
                            .await;
                    }
                    Err(error) => {
                        id = Err(error);
                    }
                }
            }
            let id = match id {
                Ok(id) => id,
                Err(error @ GatewayError::TokenInvalid { .. }) => {
                    self.retire_account(&account.email, "token 失效，无法续期")?;
                    return Err(error);
                }
                Err(error) if error.is_account_dead() => {
                    self.retire_account(&account.email, &format!("账号不可用 ({error})"))?;
                    return Err(error);
                }
                Err(error) => return Err(error),
            };
            // 上传成功后写入缓存;失败仅是下一轮多传一次。
            if let Some(cache) = &self.file_cache {
                cache.put(&account.email, thread_id, &content_hash, &id);
            }
            crate::trace_info!(
                "dispatcher",
                "{} -> imagegen reference uploaded file={} type={} bytes={}",
                account.email,
                id,
                media_type,
                data.len()
            );
            (id, true)
        };
        Ok(UploadedReference {
            id,
            media_type,
            data,
            cache_hit: !fresh,
        })
    }

    /// 记录生图参考图的 Vision 日志(失败不阻断生图),返回成功落盘的 content_hash 列表。
    pub(crate) fn record_reference_vision(
        &self,
        log: ReferenceVisionLog<'_>,
        account_email: &str,
        uploaded: &[UploadedReference],
    ) -> Vec<String> {
        let Some(vision) = &self.vision else {
            return Vec::new();
        };
        let mut hashes = Vec::with_capacity(uploaded.len());
        for item in uploaded {
            if let Some(hash) = vision.record(crate::vision::NewVisionLog {
                request_id: log.request_id,
                account_email,
                requested_model: Some(log.requested_model),
                upstream_model: Some(log.upstream_model),
                kind: "vision",
                arguments: None,
                media_type: &item.media_type,
                data: &item.data,
                cache_hit: item.cache_hit,
                upstream_url: None,
            }) {
                hashes.push(hash);
            }
        }
        hashes
    }

    /// 选号后回填文件 ID。聊天允许单张上传失败，以占位文本替代该图片。
    pub(super) async fn upload_attachments(
        &self,
        client: &RaycastClient,
        request: &mut RaycastChatRequest,
        account: &AccountRow,
        device_id: &str,
        call: &CallContext,
    ) {
        let pending = std::mem::take(&mut request.pending_uploads);
        for upload in pending {
            // 内容身份:缓存键与真客户端 fileId 去重语义对齐(同会话同图只
            // 上传一次)。Remote 先下载再算哈希 —— 下载在缓存查询之前,因为
            // 哈希即身份,URL 变化不影响命中。
            let result: Result<_, GatewayError> = async {
                let (media_type, data) =
                    prepare(client, upload.attachment, &request.image_formats).await?;
                let content_hash = crate::raycast::builder::inline_identity(&data);
                // 缓存命中:同账号同会话的同一张图,零上传直接引用
                // (真客户端每轮只回放 fileId 的行为)。
                if let Some(cache) = &self.file_cache
                    && let Some(id) = cache.get(&account.email, &request.thread_id, &content_hash)
                {
                    crate::trace_info!(
                        "dispatcher",
                        "{} -> attachment cache hit file={} bytes={}",
                        account.email,
                        id,
                        data.len()
                    );
                    return Ok((id, media_type, data, content_hash, false));
                }
                let id = client
                    .upload_file(
                        &account.access_token,
                        device_id,
                        &request.thread_id,
                        &crate::core::attachment::upload_filename(&media_type, &data),
                        &media_type,
                        &data,
                    )
                    .await?;
                Ok((id, media_type, data, content_hash, true))
            }
            .await;
            match result {
                Ok((id, media_type, data, content_hash, fresh)) => {
                    if fresh {
                        crate::trace_info!(
                            "dispatcher",
                            "{} -> attachment uploaded file={} type={} bytes={}",
                            account.email,
                            id,
                            media_type,
                            data.len()
                        );
                        // 上传成功后写入缓存;失败仅是下一轮多传一次。
                        if let Some(cache) = &self.file_cache {
                            cache.put(&account.email, &request.thread_id, &content_hash, &id);
                        }
                    }
                    // Vision 日志:识图附件按内容落盘(含缓存命中轮,与 fileId
                    // 缓存语义一致 —— 每轮的请求记录都能看到图)。失败不阻断。
                    if let Some(vision) = &self.vision {
                        vision.record(crate::vision::NewVisionLog {
                            request_id: &call.request.request_id,
                            account_email: &account.email,
                            requested_model: Some(&call.requested_model),
                            upstream_model: Some(&call.upstream_model),
                            kind: "vision",
                            arguments: None,
                            media_type: &media_type,
                            data: &data,
                            cache_hit: !fresh,
                            upstream_url: None,
                        });
                    }
                    if let Some(message) = request.messages.get_mut(upload.message_index) {
                        message
                            .content
                            .attachments
                            .get_or_insert_with(Vec::new)
                            .push(RaycastAttachment::image(id));
                    }
                }
                Err(error) => {
                    // 下载失败 / 格式不支持 / 内容无效 / 上传失败都走这里:
                    // 降级逻辑一致,日志用中性措辞避免误指原因。
                    crate::trace_warn!(
                        "dispatcher",
                        "{} -> attachment processing failed, dropping image: {}",
                        account.email,
                        error
                    );
                    if let Some(message) = request.messages.get_mut(upload.message_index) {
                        message.content.text.push(' ');
                        message
                            .content
                            .text
                            .push_str(crate::core::message::IMAGE_OMITTED_PLACEHOLDER);
                        if message
                            .content
                            .attachments
                            .as_ref()
                            .is_some_and(Vec::is_empty)
                        {
                            message.content.attachments = None;
                        }
                    }
                }
            }
        }
        // Any message still carrying an empty attachments array had all its
        // uploads fail; strip the field to keep the wire shape honest.
        for message in &mut request.messages {
            if message
                .content
                .attachments
                .as_ref()
                .is_some_and(|ids| ids.is_empty())
            {
                message.content.attachments = None;
            }
        }
    }
}
