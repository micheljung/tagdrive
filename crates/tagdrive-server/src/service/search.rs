//! Name search (`GET /search`): substring terms on `name_key`, type / label / modification filters, two sort
//! orders, plus the ancestor folders of each page so clients can show every hit's location.

use tagdrive_core::api::{NodeSnapshot, SearchAncestor, SearchPage, SearchSort, SearchType};
use tagdrive_core::name::name_key;
use tagdrive_core::{LabelId, UserId};
use tagdrive_db::nodes::{Node, KIND_FILE, KIND_FOLDER};
use tagdrive_db::search::Filter;

use super::{
    authz, clamp_limit, decode_token, encode_token, node_snapshots, opt_id, parse_id, split_page,
    DriveService, ServiceResult,
};

pub(crate) const IMAGE: &[&str] = &[
    "avif", "bmp", "gif", "heic", "heif", "ico", "jpeg", "jpg", "png", "svg", "tif", "tiff", "webp",
];
pub(crate) const VIDEO: &[&str] = &[
    "3gp", "avi", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "ogv", "webm", "wmv",
];
pub(crate) const AUDIO: &[&str] = &[
    "aac", "aif", "aiff", "flac", "m4a", "mid", "midi", "mp3", "oga", "ogg", "opus", "wav", "wma",
];
pub(crate) const DOCUMENT: &[&str] = &[
    "csv", "doc", "docx", "epub", "md", "odp", "ods", "odt", "pdf", "ppt", "pptx", "rtf", "tex",
    "txt", "xls", "xlsx",
];
pub(crate) const ARCHIVE: &[&str] = &[
    "7z", "bz2", "gz", "rar", "tar", "tbz2", "tgz", "txz", "xz", "zip", "zst",
];

/// `nodes.kind` and the extension table (lowercase, no dot) of a type filter.
fn type_filter(t: SearchType) -> (&'static str, Option<&'static [&'static str]>) {
    match t {
        SearchType::Folder => (KIND_FOLDER, None),
        SearchType::File => (KIND_FILE, None),
        SearchType::Image => (KIND_FILE, Some(IMAGE)),
        SearchType::Video => (KIND_FILE, Some(VIDEO)),
        SearchType::Audio => (KIND_FILE, Some(AUDIO)),
        SearchType::Document => (KIND_FILE, Some(DOCUMENT)),
        SearchType::Archive => (KIND_FILE, Some(ARCHIVE)),
    }
}

/// Query terms: split on whitespace, each in `name_key` form (which applies NFC first; splitting before NFC is
/// equivalent because canonical (de)composition never creates or removes whitespace).
fn terms(q: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    q.split_whitespace()
        .map(name_key)
        .filter(|t| !t.is_empty() && seen.insert(t.clone()))
        .collect()
}

/// Search parameters (`GET /search`); every filter is optional.
#[derive(Debug, Clone, Default)]
pub struct SearchQuery<'a> {
    /// Whitespace-separated terms; all must occur in the name (case- and normalization-insensitive).
    pub q: &'a str,
    pub kind: Option<SearchType>,
    /// Labels that must all be assigned; foreign or missing → `not_found`.
    pub labels: &'a [LabelId],
    /// Only nodes with `updated_at >= modified_after`.
    pub modified_after: Option<i64>,
    pub sort: SearchSort,
}

impl DriveService {
    /// `GET /search`: live non-root nodes of `user` matching `query`, one keyset page in `query.sort` order,
    /// with the folders from the root down to each item's parent.
    pub async fn search(
        &self,
        user: UserId,
        query: &SearchQuery<'_>,
        after: Option<&str>,
        limit: u32,
    ) -> ServiceResult<SearchPage> {
        let limit = clamp_limit(limit);
        let user_id = user.to_string();
        let terms = terms(query.q);
        let (kind, extensions) = query.kind.map(type_filter).unzip();
        let mut conn = self.db().read().await?;
        let mut label_ids = Vec::with_capacity(query.labels.len());
        for l in query.labels {
            label_ids.push(authz::label(&mut conn, &user_id, *l).await?.id);
        }
        let filter = Filter {
            owner_id: &user_id,
            terms: &terms,
            kind,
            extensions: extensions.flatten(),
            label_ids: &label_ids,
            modified_after: query.modified_after,
        };
        let (rows, next): (Vec<Node>, Option<String>) = match query.sort {
            SearchSort::Name => {
                let after: Option<(String, String)> = after.map(decode_token).transpose()?;
                let after = after.as_ref().map(|(k, id)| (k.as_str(), id.as_str()));
                let rows =
                    tagdrive_db::search::by_name(&mut conn, &filter, after, limit + 1).await?;
                let (rows, more) = split_page(rows, limit);
                let next = if more {
                    rows.last().map(|r| encode_token(&(&r.name_key, &r.id)))
                } else {
                    None
                };
                (rows, next)
            }
            SearchSort::Modified => {
                let after: Option<(i64, String)> = after.map(decode_token).transpose()?;
                let after = after.as_ref().map(|(at, id)| (*at, id.as_str()));
                let rows =
                    tagdrive_db::search::by_modified(&mut conn, &filter, after, limit + 1).await?;
                let (rows, more) = split_page(rows, limit);
                let next = if more {
                    rows.last().map(|r| encode_token(&(r.updated_at, &r.id)))
                } else {
                    None
                };
                (rows, next)
            }
        };
        let mut parents: Vec<String> = rows.iter().filter_map(|r| r.parent_id.clone()).collect();
        parents.sort();
        parents.dedup();
        let ancestors = tagdrive_db::search::ancestors(&mut conn, &user_id, &parents)
            .await?
            .into_iter()
            .map(|a| {
                Ok(SearchAncestor {
                    id: parse_id(&a.id)?,
                    parent_id: opt_id(a.parent_id.as_deref())?,
                    name: a.name,
                })
            })
            .collect::<ServiceResult<_>>()?;
        let items: Vec<NodeSnapshot> = node_snapshots(&mut conn, &rows).await?;
        Ok(SearchPage {
            items,
            next,
            ancestors,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_are_nfc_split_and_folded() {
        assert_eq!(terms("  Straße\tFOO  "), ["strasse", "foo"]);
        assert_eq!(terms("Cafe\u{301}"), ["café"]);
        assert!(terms(" \n ").is_empty());
        assert_eq!(terms("a b A a"), ["a", "b"]);
    }

    #[test]
    fn extension_tables_are_lowercase_and_sorted() {
        for t in [IMAGE, VIDEO, AUDIO, DOCUMENT, ARCHIVE] {
            assert!(t.windows(2).all(|w| w[0] < w[1]), "{t:?}");
            assert!(t.iter().all(|e| *e == name_key(e) && !e.contains('.')));
        }
    }
}
