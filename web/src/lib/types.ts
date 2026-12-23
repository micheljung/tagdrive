// Wire types mirroring crates/tagdrive-core/src/api/*.rs (ids are UUID strings, times unix ms, sizes bytes).

export type NodeKind = 'folder' | 'file';
export type OnConflict = 'reject' | 'rename';

export interface NodeSnapshot {
  id: string;
  parent_id: string | null;
  kind: NodeKind;
  name: string;
  size: number;
  current_revision_id: string | null;
  version: number;
  created_at: number;
  updated_at: number;
  trashed_at: number | null;
  trash_root_id: string | null;
  original_parent_id: string | null;
  labels: string[];
}

export interface LabelSnapshot {
  id: string;
  name: string;
  color: string | null;
  created_at: number;
}

export interface Page<T> {
  items: T[];
  next: string | null;
}

/** `GET /search`: a page plus the folders from the root to each item's parent (root has name ""). */
export interface SearchPage extends Page<NodeSnapshot> {
  ancestors: { id: string; parent_id: string | null; name: string }[];
}

export interface SearchParams {
  q?: string;
  type?: string | null;
  labels?: string[];
  modified_after?: number;
  sort?: 'name' | 'modified';
  cursor?: string | null;
  limit?: number;
}

export interface Items<T> {
  items: T[];
}

export interface Me {
  id: string;
  email: string | null;
  display_name: string | null;
  is_admin: boolean;
  quota_bytes: number;
  used_bytes: number;
  pending_bytes: number;
}

export interface TokenInfo {
  id: string;
  name: string;
  prefix: string;
  created_at: number;
  last_used_at: number | null;
  expires_at: number | null;
  revoked_at: number | null;
}

export interface CreatedToken extends TokenInfo {
  token: string;
}

export interface AdminUserView {
  id: string;
  email: string | null;
  display_name: string | null;
  is_admin: boolean;
  disabled: boolean;
  quota_bytes: number;
  used_bytes: number;
  pending_bytes: number;
  created_at: number;
  last_login_at: number | null;
}

export interface AdminUserPage {
  users: AdminUserView[];
  next_after: string | null;
}

export type FileCategory = 'video' | 'image' | 'document' | 'audio' | 'archive' | 'other';

export interface UserRef {
  id: string;
  email: string | null;
  display_name: string | null;
}

export interface LargeFileView {
  id: string;
  owner: UserRef;
  /** `null` for other users' files. */
  name: string | null;
  extension: string;
  category: FileCategory;
  size: number;
}

export interface ActivityView {
  user: UserRef;
  /** `null` is a sign-in. */
  change: ChangeKind | null;
  name: string | null;
  at: number;
}

export interface AdminOverview {
  users: number;
  users_new: number;
  files: number;
  files_new: number;
  stored_bytes: number;
  disk: { total_bytes: number; used_bytes: number; free_bytes: number } | null;
  categories: { category: FileCategory; files: number; bytes: number }[];
  trashed_files: number;
  trashed_bytes: number;
  version_bytes: number;
  largest: LargeFileView[];
  activity: ActivityView[];
}

export type UploadState = 'receiving' | 'processing' | 'committed' | 'failed' | 'aborted';

export interface UploadStatus {
  id: string;
  status: UploadState;
  parent_id: string;
  name: string;
  target_node_id: string | null;
  declared_size: number;
  received_bytes: number;
  result_node_id: string | null;
  result_revision_id: string | null;
  error: string | null;
  expires_at: number;
}

export interface CreateUpload {
  parent_id?: string;
  name?: string;
  size: number;
  on_conflict?: OnConflict;
  target_node_id?: string;
  base_revision_id?: string;
  client_mtime?: number;
}

export type ChangeKind =
  | 'node.created'
  | 'node.updated'
  | 'node.revision'
  | 'node.labels'
  | 'node.trashed'
  | 'node.restored'
  | 'node.deleted'
  | 'label.created'
  | 'label.updated'
  | 'label.deleted';

export interface ChangeEvent {
  seq: number;
  kind: ChangeKind;
  origin: string | null;
  node?: NodeSnapshot;
  label?: LabelSnapshot;
  at: number;
}

export interface ChangesPage {
  events: ChangeEvent[];
  cursor: string;
  has_more: boolean;
}
