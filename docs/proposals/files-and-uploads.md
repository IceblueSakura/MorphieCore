# Files and Uploads Resource Proposals

This document covers remaining OpenAI-compatible File management and Multipart Uploads (`/v1/uploads`). The [vision-file profile](../usage/api-reference.md#vision-files) already delivers create, metadata retrieval, deletion and one authorized JSON image-edit consumer.

See [Proposals Framework](index.md) for shared boundaries and storage lifecycle review.

## Contents

- [Files and uploads](#files-and-uploads)

## Files and uploads

Remaining Files/multipart Uploads are selected for stage 4. They extend the [file authority](../architecture/runtime-and-routing.md#vision-file-authority), not Generation history.

| Method and path | Proposed operation |
|---|---|
| `GET /v1/files` | List accessible files |
| `GET /v1/files/{file_id}/content` | Read content |
| `POST /v1/uploads` | Create a bounded multipart upload |
| `POST /v1/uploads/{upload_id}/parts` | Add a part |
| `POST /v1/uploads/{upload_id}/complete` | Complete ordered parts into a usable file |
| `POST /v1/uploads/{upload_id}/cancel` | Cancel an incomplete upload |

List from the scoped index, not an upstream project-wide inventory. Before activating content retrieval, qualify the selected purpose and native content operation; a refusal does not authorize retaining a gateway copy. Cross-Provider content replicas are unselected.

Define finite storage/upload bounds, part order and byte-total validation, incomplete-upload cleanup and supported purposes. Do not adopt deprecated File status fields as a new processing state machine. Accepting a file purpose does not implement its associated fine-tuning or agent service.

Resolve resource authorization outside pure codecs. Task content may carry typed resource identity, but credentials, storage handles and trusted target mappings stay outside IR. Resource scope can restrict already authorized targets; it cannot authorize an arbitrary origin or credential.

Exit evidence: independent pagination and byte/EOF contracts, upload lifecycle and restart-consistent part mappings, access isolation, expiry and bounded streaming rather than whole-file memory retention.

