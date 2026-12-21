//! Local BM25 retrieval over crawled pages and imported Wikipedia articles.
//! Word tokens support space-separated text; character bigrams support CJK.

pub(crate) mod dashboard;
pub(crate) mod files;
mod lemma;
pub mod maintenance;
mod mixed_script;
mod query;
mod references;
mod release;
pub mod schedule;
pub mod schema;
pub mod tokenizer;
pub mod vector;

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tantivy::collector::{Count, DocSetCollector, TopDocs};
use tantivy::directory::MmapDirectory;
use tantivy::indexer::UserOperation;
use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, ConstScoreQuery, DisjunctionMaxQuery, Occur, PhraseQuery,
    Query, QueryParser, RangeQuery, RegexQuery, TermQuery, TermSetQuery,
};
use tantivy::schema::{Field, IndexRecordOption, Value};
use tantivy::{
    DocId, Index, IndexReader, IndexWriter, ReloadPolicy, Score, SegmentReader, TantivyDocument,
    TantivyError, Term, doc,
};

pub use maintenance::{BackupManifest, CompactReport, MigrateReport, RestoreReport, VerifyReport};
pub use schema::{IndexMeta, MIN_SCHEMA_VERSION, SCHEMA_VERSION};
pub use vector::VectorStore;

use references::{boost_visible_terms, rank_references};
use schema::{
    Fields, FieldsV4, INDEXED_AT, build_schema, canonical_domain_key, domain_suffixes, url_words,
};

/// Minimal document identity used to compare an offline distribution with v4.
#[derive(serde::Serialize)]
pub struct DocumentFingerprint {
    pub lang: String,
    pub hash: u64,
}

/// One page ready to be indexed.
#[derive(Debug, Clone, Copy)]
pub struct Page<'a> {
    pub url: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub lang: &'a str,
    /// Short excerpt shown in result lists. Empty falls back to the start of
    /// the body.
    pub snippet: &'a str,
}

impl Page<'_> {
    fn excerpt(&self, directives: crate::crawl::Directives) -> String {
        if directives.max_snippet == Some(0) {
            return String::new();
        }
        let mut snippet = if self.snippet.is_empty() {
            crate::crawl::snippet(self.body, SNIPPET_CHARS)
        } else {
            self.snippet.to_string()
        };
        if let Some(limit) = directives.max_snippet
            && let Some((end, _)) = snippet.char_indices().nth(limit)
        {
            snippet.truncate(end);
        }
        snippet
    }
}

/// One search hit.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub url: String,
    pub title: String,
    pub snippet: String,
    /// BM25 score, optionally blended with the semantic score by the caller.
    pub score: f32,
    /// Cosine similarity between the query and this page, set by the caller
    /// that holds an embeddings endpoint. None when the hit was ranked by
    /// BM25 alone.
    pub semantic: Option<f32>,
}

/// Weight of a title match against a body match.
const TITLE_BOOST: f32 = 3.0;
/// Weight of a match in the words of the URL (host and path).
const URL_BOOST: f32 = 1.5;
/// Extra weight for pages that contain the whole query as a phrase.
const PHRASE_BOOST: f32 = 2.0;
/// Weight of a contiguous CJK term against its separate bigrams.
const CJK_PROXIMITY_BOOST: f32 = 0.5;
/// Longest stored snippet, in characters.
const SNIPPET_CHARS: usize = 300;
const MAX_INDEX_URL_BYTES: usize = 8192;
const RERANK_WINDOW: usize = 128;
const MAX_QUERY_BYTES: usize = 16_384;
pub(crate) const MAX_SEARCH_WINDOW: usize = 10_000;
/// Memory shared by the indexing threads.
const WRITER_MEMORY_BYTES: usize = 256_000_000;
/// Largest share a freshly indexed page gains when recency matters.
const RECENCY_BOOST: f32 = 0.15;
/// Age at which half of the recency boost is gone.
const RECENCY_HALF_DAYS: f32 = 30.0;

/// An opened local index.
pub struct LocalIndex {
    generation: Option<String>,
    path: PathBuf,
    index: Index,
    graph: crate::ranking::Cache,
    reader: IndexReader,
    fields: Fields,
    /// Present only for the process that writes the index. Compaction takes
    /// the writer out while it waits for running merges.
    writer: Option<Mutex<Option<IndexWriter>>>,
    vectors: Mutex<Option<vector::CachedVectors>>,
    covered: Mutex<Option<ScopeCoverage>>,
    _operation_lock: Option<File>,
}

/// One proof per reader that a specific immutable URL set covers every live
/// document. A weak reference neither retains the set nor aliases a new one.
struct ScopeCoverage {
    urls: Weak<HashSet<String>>,
    generation: u64,
}

/// Restrictions and preferences of one search.
#[derive(Debug, Clone, Default)]
pub struct SearchOptions<'a> {
    /// Window of the ranking to return.
    pub range: std::ops::Range<usize>,
    pub include_domains: &'a [String],
    pub exclude_domains: &'a [String],
    /// Accept pages that hold only one of the content words.
    pub loose: bool,
    /// Slightly prefer pages indexed recently. Schema 3 ignores this.
    pub prefer_recent: bool,
    /// Only pages indexed at or after this time, in seconds since the Unix
    /// epoch. An error on schema 3, which cannot filter by time.
    pub indexed_after: Option<u64>,
}

/// True when the text contains Japanese or Chinese characters.
pub fn has_cjk(text: &str) -> bool {
    text.chars().any(is_cjk)
}

fn new_writer(index: &Index) -> Result<IndexWriter, String> {
    maintenance::with_lock_grace(
        || index.writer(WRITER_MEMORY_BYTES),
        |error| {
            matches!(
                error,
                TantivyError::LockFailure(tantivy::directory::error::LockError::LockBusy, _)
            )
        },
    )
    .map_err(|error| format!("writer: {error}"))
}

/// Commits, waiting out readers that briefly hold `meta.json` open.
fn commit_writer(writer: &mut IndexWriter) -> Result<(), String> {
    const ATTEMPTS: u32 = 10;
    let mut attempt = 1;
    loop {
        match writer.commit() {
            Ok(_) => return Ok(()),
            // Windows cannot replace an open file, and every reader polls this one.
            // A failed commit keeps its segments, so committing again is safe.
            Err(TantivyError::IoError(error))
                if cfg!(windows)
                    && error.kind() == std::io::ErrorKind::PermissionDenied
                    && attempt < ATTEMPTS =>
            {
                std::thread::sleep(Duration::from_millis(20) * attempt);
                attempt += 1;
            }
            Err(error) => return Err(format!("commit: {error}")),
        }
    }
}

impl LocalIndex {
    /// Open the index for reading. Safe to call from any number of processes,
    /// including while a crawl is writing.
    pub fn open(path: &Path) -> Result<Self, String> {
        if release::managed(path)? {
            return release::open(path);
        }
        Self::open_inner(path, false, false)
    }

    /// Identifier of the verified release backing this reader, if managed.
    pub fn generation(&self) -> Option<&str> {
        self.generation.as_deref()
    }

    /// Fail before starting maintenance or transmitting documents for embedding.
    /// This checks the release boundary, not operating-system permissions.
    pub fn ensure_unpublished(path: &Path) -> Result<(), String> {
        let path = maintenance::resolve(path)?;
        if release::sealed(&path) || release::managed(&path)? {
            return Err("published index generations are read-only".into());
        }
        Ok(())
    }

    /// Open the index for writing. Only one process may hold this at a time.
    pub fn open_for_write(path: &Path) -> Result<Self, String> {
        Self::open_inner(path, true, true)
    }

    fn open_existing_writer(path: &Path) -> Result<Self, String> {
        Self::open_inner(path, true, false)
    }

    fn open_inner(path: &Path, writable: bool, create: bool) -> Result<Self, String> {
        let path = maintenance::resolve(path)?;
        let path = path.as_path();
        let immutable = release::sealed(path);
        let operation_lock = writable
            .then(|| maintenance::lock_operation(path))
            .transpose()?;
        // Only the writer creates the directory: a reader that finds nothing
        // must not litter the working tree with an empty index.
        if create {
            std::fs::create_dir_all(path).map_err(|error| format!("create {path:?}: {error}"))?;
        } else if !path.exists() {
            return Err(format!("no index at {path:?}"));
        }
        let directory =
            MmapDirectory::open(path).map_err(|error| format!("open {path:?}: {error}"))?;
        let exists = Index::exists(&directory)
            .map_err(|error| format!("inspect index at {path:?}: {error}"))?;
        maintenance::validate_managed_file(path)?;
        let index = if create && !exists {
            Index::create_in_dir(path, build_schema())
                .map_err(|error| format!("create index: {error}"))?
        } else {
            maintenance::read_commit_metadata(path)?;
            Index::open(directory).map_err(|error| format!("open index at {path:?}: {error}"))?
        };
        maintenance::validate_managed_index(&index)?;
        tokenizer::register(index.tokenizers())?;
        let fields = Fields::resolve(&index.schema()).map_err(|error| {
            format!("the index at {path:?} was {error}; rebuild it with `rustxng-index crawl`")
        })?;
        let meta = IndexMeta::load(path)?;
        if let Some(meta) = &meta {
            meta.check(fields.version())
                .map_err(|error| format!("open index at {path:?}: {error}"))?;
        }
        let reader = index
            .reader_builder()
            .reload_policy(if immutable {
                ReloadPolicy::Manual
            } else {
                ReloadPolicy::OnCommitWithDelay
            })
            .try_into()
            .map_err(|error| format!("reader: {error}"))?;
        let writer = writable.then(|| new_writer(&index)).transpose()?;
        // Also repairs an index whose creation stopped before this file.
        if writable && meta.is_none() && fields.v4.is_some() {
            IndexMeta::current(&index, indexed_now()).save(path)?;
        }
        Ok(Self {
            generation: None,
            path: path.to_path_buf(),
            index,
            graph: crate::ranking::Cache::new(path),
            reader,
            fields,
            writer: writer.map(|writer| Mutex::new(Some(writer))),
            vectors: Mutex::new(None),
            covered: Mutex::default(),
            _operation_lock: operation_lock,
        })
    }

    /// Schema version of the opened index.
    pub fn schema_version(&self) -> u32 {
        self.fields.version()
    }

    /// Legacy XYZSearch schema 4 still uses the schema 3 tokenizers.
    pub fn uses_v4_tokenizers(&self) -> bool {
        self.fields.v4.is_some()
    }

    /// Number of indexed documents.
    pub fn document_count(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// Whether this URL is already indexed (committed documents only).
    /// Lets a later crawl continue where the previous one stopped instead of
    /// indexing the same pages twice.
    pub fn has_url(&self, url: &str) -> bool {
        matches!(self.stored_document(url), Ok(Some(_)))
    }

    /// When this URL was indexed, in seconds since the Unix epoch.
    ///
    /// Lets a crawl skip pages that are already fresh instead of downloading
    /// them again (`--since`).
    pub fn indexed_at(&self, url: &str) -> Result<Option<u64>, String> {
        let Some(document) = self.stored_document(url)? else {
            return Ok(None);
        };
        Ok(document
            .get_first(self.fields.indexed_at)
            .and_then(|value| value.as_u64()))
    }

    /// Fingerprint of the indexed title and body, see
    /// [`content_hash`](schema::content_hash).
    ///
    /// None for an unknown URL and on schema 3.
    pub fn content_hash(&self, url: &str) -> Result<Option<u64>, String> {
        let Some(v4) = self.fields.v4 else {
            return Ok(None);
        };
        Ok(self.stored_document(url)?.and_then(|document| {
            document
                .get_first(v4.content_hash)
                .and_then(|value| value.as_u64())
        }))
    }

    /// Every indexed URL, sorted. Used by a crawl's deletion pass.
    pub fn urls(&self) -> Result<Vec<String>, String> {
        let mut urls = Vec::new();
        self.visit_documents(|url, _| {
            if !url.is_empty() {
                urls.push(url.to_owned());
            }
            Ok(())
        })?;
        urls.sort();
        Ok(urls)
    }

    /// Return live URLs and their language and content hash from a single commit.
    pub fn inventory(&self) -> Result<BTreeMap<String, DocumentFingerprint>, String> {
        let v4 = self.fields.v4.ok_or("inventory requires RustXNG v4")?;
        let mut entries = BTreeMap::new();
        self.visit_documents(|url, doc| {
            let lang = doc
                .get_first(self.fields.lang)
                .and_then(|v| v.as_str())
                .ok_or("missing language")?
                .to_owned();
            let hash = doc
                .get_first(v4.content_hash)
                .and_then(|v| v.as_u64())
                .ok_or("missing v4 content hash")?;
            if url.is_empty()
                || entries
                    .insert(url.to_owned(), DocumentFingerprint { lang, hash })
                    .is_some()
            {
                return Err("empty or duplicate committed URL".into());
            }
            Ok(())
        })?;
        Ok(entries)
    }

    fn visit_documents(
        &self,
        mut visit: impl FnMut(&str, &TantivyDocument) -> Result<(), String>,
    ) -> Result<(), String> {
        let searcher = self.reader.searcher();
        let addresses = searcher
            .search(&AllQuery, &DocSetCollector)
            .map_err(|error| format!("list documents: {error}"))?;
        // Read adjacent stored documents together to avoid repeatedly decompressing a block.
        let mut addresses: Vec<_> = addresses.into_iter().collect();
        addresses.sort_unstable();
        for address in addresses {
            let document: TantivyDocument = searcher
                .doc(address)
                .map_err(|error| format!("doc: {error}"))?;
            let url = document
                .get_first(self.fields.url)
                .and_then(|value| value.as_str())
                .unwrap_or_default();
            visit(url, &document)?;
        }
        Ok(())
    }

    /// The current title and permitted search excerpt, without a ranking query.
    pub fn result_for_url(&self, url: &str) -> Result<Option<Hit>, String> {
        Ok(self.stored_document(url)?.map(|doc| self.hit(&doc, 0.0)))
    }

    /// The stored document of one URL, if the index holds it.
    fn stored_document(&self, url: &str) -> Result<Option<TantivyDocument>, String> {
        check_url_size(url)?;
        let searcher = self.reader.searcher();
        let query = TermQuery::new(
            Term::from_field_text(self.fields.url, url),
            IndexRecordOption::Basic,
        );
        let hits = searcher
            .search(&query, &TopDocs::with_limit(1).order_by_score())
            .map_err(|error| format!("find document: {error}"))?;
        let Some((_, address)) = hits.first() else {
            return Ok(None);
        };
        searcher
            .doc(*address)
            .map(Some)
            .map_err(|error| format!("doc: {error}"))
    }

    /// Does this schema track same-language aliases across crawls?
    pub fn supports_canonical_aliases(&self) -> bool {
        self.fields.canonical_lang.is_some()
    }

    /// A language or canonical-link change matters even with identical page text.
    pub fn matches_crawled(&self, url: &str, lang: &str, canonical: &str) -> Result<bool, String> {
        self.matches_stored(url, lang, canonical, None)
    }

    /// Match the excerpt too. X-Robots-Tag can change without changing the text.
    pub fn matches_crawled_page(
        &self,
        page: &Page<'_>,
        canonical: &str,
        directives: crate::crawl::Directives,
    ) -> Result<bool, String> {
        self.matches_stored(
            page.url,
            page.lang,
            canonical,
            Some(&page.excerpt(directives)),
        )
    }

    fn matches_stored(
        &self,
        url: &str,
        lang: &str,
        canonical: &str,
        snippet: Option<&str>,
    ) -> Result<bool, String> {
        let Some(document) = self.stored_document(url)? else {
            return Ok(false);
        };
        if let Some(expected) = snippet
            && document
                .get_first(self.fields.snippet)
                .and_then(|v| v.as_str())
                != Some(expected)
        {
            return Ok(false);
        }
        if document
            .get_first(self.fields.lang)
            .and_then(|v| v.as_str())
            != Some(lang)
        {
            return Ok(false);
        }
        let Some(field) = self.fields.canonical_lang else {
            return Ok(true);
        };
        let key = (canonical != url).then(|| schema::alias_key(lang, canonical));
        Ok(document.get_first(field).and_then(|v| v.as_str()) == key.as_deref())
    }

    /// Language of a committed page, for resolving same-language aliases.
    pub fn language(&self, url: &str) -> Result<Option<String>, String> {
        Ok(self.stored_document(url)?.and_then(|document| {
            document
                .get_first(self.fields.lang)
                .and_then(|v| v.as_str().map(str::to_owned))
        }))
    }

    /// Replace this URL's page. Changes become visible after commit.
    pub fn add(&self, page: &Page<'_>) -> Result<(), String> {
        self.add_at(page, indexed_now(), None)
    }

    /// A translated page keeps its own URL. Only an alias in the same
    /// language can replace it through a shared canonical link.
    pub fn add_crawled(&self, page: &Page<'_>, canonical: &str) -> Result<(), String> {
        self.add_at(page, indexed_now(), Some(canonical))
    }

    /// Store search text and its permitted excerpt separately.
    pub fn add_with_directives(
        &self,
        page: &Page<'_>,
        canonical: Option<&str>,
        directives: crate::crawl::Directives,
    ) -> Result<(), String> {
        if directives.noindex {
            return self.remove(page.url);
        }
        self.write_page(page, indexed_now(), canonical, directives)
    }

    /// Add a page with a given index time. Tests pin the stamp; production
    /// goes through [`add`](Self::add).
    fn add_at(
        &self,
        page: &Page<'_>,
        indexed_at: u64,
        canonical: Option<&str>,
    ) -> Result<(), String> {
        self.write_page(
            page,
            indexed_at,
            canonical,
            crate::crawl::Directives::default(),
        )
    }

    fn write_page(
        &self,
        page: &Page<'_>,
        indexed_at: u64,
        canonical: Option<&str>,
        directives: crate::crawl::Directives,
    ) -> Result<(), String> {
        check_url_size(page.url)?;
        let snippet = page.excerpt(directives);
        let mut document = doc!(
            self.fields.url_text => url_words(page.url),
            self.fields.snippet => snippet,
            self.fields.url => page.url.to_string(),
            self.fields.title => page.title.to_string(),
            self.fields.body => page.body.to_string(),
            self.fields.lang => page.lang.to_string(),
            self.fields.indexed_at => indexed_at,
        );
        // Schema 3 would index every letter pair of an English page, which
        // doubles the index for queries it can never answer.
        for (field, text) in [
            (self.fields.title_ja, page.title),
            (self.fields.body_ja, page.body),
        ] {
            if self.uses_bigrams(text) {
                document.add_text(field, text);
            }
        }
        if let Some(v4) = self.fields.v4 {
            for domain in domain_suffixes(page.url) {
                document.add_text(v4.domains, domain);
            }
            document.add_u64(v4.content_hash, schema::content_hash(page.title, page.body));
        }
        let mut updates = Vec::with_capacity(3);
        updates.push(UserOperation::Delete(Term::from_field_text(
            self.fields.url,
            page.url,
        )));
        if let (Some(field), Some(url)) = (self.fields.canonical_lang, canonical) {
            check_url_size(url)?;
            let key = schema::alias_key(page.lang, url);
            if page.url != url {
                document.add_text(field, &key);
            }
            updates.push(UserOperation::Delete(Term::from_field_text(field, &key)));
        }
        updates.push(UserOperation::Add(document));
        self.with_writer(|writer| {
            writer
                .run(updates)
                .map_err(|error| format!("replace document: {error}"))
        })?;
        Ok(())
    }

    fn with_writer<T>(
        &self,
        operation: impl FnOnce(&mut IndexWriter) -> Result<T, String>,
    ) -> Result<T, String> {
        let writer = self.writer.as_ref().ok_or("index opened read-only")?;
        let mut writer = writer.lock().map_err(|_| "writer poisoned")?;
        operation(writer.as_mut().ok_or("index writer is closed")?)
    }

    /// Remove a URL, for example after a recrawl discovers `noindex`.
    pub fn remove(&self, url: &str) -> Result<(), String> {
        check_url_size(url)?;
        self.with_writer(|writer| {
            writer.delete_term(Term::from_field_text(self.fields.url, url));
            Ok(())
        })
    }

    /// Flush everything added so far and make it searchable.
    pub fn commit(&self) -> Result<(), String> {
        if self.writer.is_some() {
            self.with_writer(commit_writer)?;
        }
        self.reload()
    }

    /// Show the latest commit of any process and the current vectors.
    ///
    /// Fails when the index was replaced by one with another schema; it must
    /// be opened again then.
    pub fn reload(&self) -> Result<(), String> {
        let current = self
            .index
            .load_metas()
            .map_err(|error| format!("reload: {error}"))?;
        if current.schema != self.index.schema() {
            return Err("the index schema changed; open the index again".to_string());
        }
        *self.vectors.lock().map_err(|_| "vector cache poisoned")? = None;
        self.reader
            .reload()
            .map_err(|error| format!("reload: {error}"))
    }

    /// Add or replace one page and make it searchable at once.
    ///
    /// Every call commits; use [`add`](Self::add) for many pages.
    pub fn upsert_page(&self, page: &Page<'_>) -> Result<(), String> {
        self.add(page)?;
        self.commit()
    }

    /// Delete one page at once. Returns whether it was searchable before.
    pub fn delete_url(&self, url: &str) -> Result<bool, String> {
        let existed = self.stored_document(url)?.is_some();
        self.remove(url)?;
        self.commit()?;
        Ok(existed)
    }

    /// Rank the indexed pages for a query.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Hit>, String> {
        self.search_with(query, limit, false)
    }

    /// Like [`search`](Self::search), but a page needs only one of the content
    /// words, and the ranking decides. For a large general index (an
    /// encyclopedia), where almost every question has a page that holds only
    /// some of its words.
    pub fn search_loose(&self, query: &str, limit: usize) -> Result<Vec<Hit>, String> {
        self.search_with(query, limit, true)
    }

    fn search_with(&self, query: &str, limit: usize, loose: bool) -> Result<Vec<Hit>, String> {
        self.search_filtered(query, limit, &[], &[], loose)
    }

    /// Apply host restrictions before selecting the best `limit` documents.
    pub fn search_filtered(
        &self,
        query: &str,
        limit: usize,
        include_domains: &[String],
        exclude_domains: &[String],
        loose: bool,
    ) -> Result<Vec<Hit>, String> {
        self.search_range(query, 0..limit, include_domains, exclude_domains, loose)
    }

    /// Search a result window without counting filtered-out pages.
    pub fn search_range(
        &self,
        query: &str,
        range: std::ops::Range<usize>,
        include_domains: &[String],
        exclude_domains: &[String],
        loose: bool,
    ) -> Result<Vec<Hit>, String> {
        self.search_scoped_range(query, range, include_domains, exclude_domains, loose, None)
    }

    pub(crate) fn search_scoped_range(
        &self,
        query: &str,
        range: std::ops::Range<usize>,
        include_domains: &[String],
        exclude_domains: &[String],
        loose: bool,
        urls: Option<&Arc<HashSet<String>>>,
    ) -> Result<Vec<Hit>, String> {
        check_query_size(query)?;
        self.search_lexical(
            query,
            &SearchOptions {
                range,
                include_domains,
                exclude_domains,
                loose,
                prefer_recent: query::wants_recent(query),
                indexed_after: None,
            },
            true,
            urls,
        )
    }

    /// Rank an isolated set of pages with the same lexical search as the local
    /// index. No directory, live graph, external lemmatizer or wall-clock
    /// recency is consulted. A single segment fixes insertion order for ties.
    pub fn rank_snapshot(query: &str, pages: &[Page<'_>]) -> Result<Vec<Hit>, String> {
        let index = Index::create_in_ram(build_schema());
        tokenizer::register(index.tokenizers())?;
        let fields = Fields::resolve(&index.schema())?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(|e| format!("snapshot reader: {e}"))?;
        let writer = index
            .writer_with_num_threads(1, 32_000_000)
            .map_err(|e| format!("snapshot writer: {e}"))?;
        let snapshot = Self {
            generation: None,
            path: PathBuf::new(),
            index,
            graph: crate::ranking::Cache::new(Path::new("")),
            reader,
            fields,
            writer: Some(Mutex::new(Some(writer))),
            vectors: Mutex::new(None),
            covered: Mutex::default(),
            _operation_lock: None,
        };
        for page in pages {
            snapshot.add_at(page, 0, None)?;
        }
        snapshot.commit()?;
        snapshot.search_lexical(
            query,
            &SearchOptions {
                range: 0..pages.len(),
                ..Default::default()
            },
            false,
            None,
        )
    }

    /// Search with every available restriction and preference.
    pub fn search_with_options(
        &self,
        query: &str,
        options: &SearchOptions<'_>,
    ) -> Result<Vec<Hit>, String> {
        self.search_lexical(query, options, true, None)
    }

    fn url_filter(
        &self,
        searcher: &tantivy::Searcher,
        urls: &Arc<HashSet<String>>,
    ) -> Result<Option<TermSetQuery>, String> {
        if urls.is_empty() {
            return Err("empty local URL scope".into());
        }
        let generation = searcher.generation().generation_id();
        let identity = Arc::downgrade(urls);
        let may_cover = searcher.num_docs() <= urls.len() as u64;
        if may_cover
            && self
                .covered
                .lock()
                .map_err(|_| "scope lock poisoned")?
                .as_ref()
                .is_some_and(|proof| proof.generation == generation && proof.urls.ptr_eq(&identity))
        {
            return Ok(None);
        }
        let query = TermSetQuery::new(
            urls.iter()
                .map(|url| Term::from_field_text(self.fields.url, url)),
        );
        // Equal counts alone cannot prove coverage. Use this exact query on
        // the same snapshot that will run TopDocs, including committed deletes.
        if may_cover
            && searcher
                .search(&query, &Count)
                .map_err(|e| format!("URL scope: {e}"))? as u64
                == searcher.num_docs()
        {
            *self.covered.lock().map_err(|_| "scope lock poisoned")? = Some(ScopeCoverage {
                urls: identity,
                generation,
            });
            return Ok(None);
        }
        Ok(Some(query))
    }

    fn search_lexical(
        &self,
        query: &str,
        options: &SearchOptions<'_>,
        use_local_signals: bool,
        urls: Option<&Arc<HashSet<String>>>,
    ) -> Result<Vec<Hit>, String> {
        check_query_size(query)?;
        let range = &options.range;
        let (include_domains, exclude_domains) = (options.include_domains, options.exclude_domains);
        let limit = range.end.saturating_sub(range.start);
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        if range.end > MAX_SEARCH_WINDOW {
            return Err("local search window exceeds 10000 results".to_string());
        }
        if include_domains.len().saturating_add(exclude_domains.len()) > 64
            || include_domains
                .iter()
                .chain(exclude_domains)
                .any(|domain| domain.len() > 2048)
        {
            return Err("local search domain filters exceed their size limit".to_string());
        }
        let words = if self.uses_v4_tokenizers() {
            query::query_terms(trimmed)?
        } else {
            content_words(trimmed)
        };
        if words.is_empty() {
            return Ok(Vec::new());
        }
        if words.len() > query::MAX_QUERY_TERMS
            || words.iter().any(|word| word.chars().count() > 256)
        {
            return Err("local search query has too many terms".to_string());
        }
        let needed = if options.loose {
            1
        } else {
            required_matches(words.len())
        };
        let cjk_query = has_cjk(trimmed);
        let lemmas = if use_local_signals {
            lemma::lookup(&words).unwrap_or_default()
        } else {
            Default::default()
        };
        let terms = words
            .iter()
            .map(|word| {
                let literal = self.word_query(word, cjk_query);
                match lemmas.get(word) {
                    Some(base) => Box::new(BooleanQuery::union(vec![
                        literal,
                        self.word_query(base, cjk_query),
                    ])) as Box<dyn Query>,
                    None => literal,
                }
            })
            .collect();
        let mut required: Vec<Box<dyn Query>> = vec![Box::new(
            BooleanQuery::union_with_minimum_required_clauses(terms, needed),
        )];
        let searcher = self.reader.searcher();
        let strict = self.uses_v4_tokenizers() && !options.loose;
        let question = strict && words.len() >= 3;
        let identifiers = if question {
            self.named_references(&searcher, trimmed, &words, &mut required)?
        } else {
            HashSet::new()
        };
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();

        if self.uses_v4_tokenizers() && words.len() > 1 && cjk_query && is_plain_query(trimmed) {
            for (term, variant) in [
                ("入門", "チュートリアル"),
                ("インタプリタ", "インタープリタ"),
            ] {
                if words.iter().any(|word| word == term)
                    && !words.iter().any(|word| word == variant)
                {
                    let bonus = self.literal_word_query(variant, true);
                    clauses.push((Occur::Should, Box::new(BoostQuery::new(bonus, 0.5))));
                }
            }
        }

        // Reward coverage across the body even when the heading only
        // mentions part of the question.
        if question && trimmed.is_ascii() {
            let body: Vec<_> = words
                .iter()
                .filter(|word| references::context_word(word))
                .map(|word| term_in_fields(word, &[(self.fields.body, PHRASE_BOOST)]))
                .collect();
            if body.len() >= 3 {
                clauses.push((Occur::Should, Box::new(BooleanQuery::intersection(body))));
            }
        }

        // URL terms have no positions; phrases only use title and body.
        if words.len() >= 2 {
            let mut parser =
                QueryParser::for_index(&self.index, vec![self.fields.title, self.fields.body]);
            parser.set_field_boost(self.fields.title, TITLE_BOOST);
            let literal = trimmed.replace('\\', "\\\\").replace('"', "\\\"");
            if let Ok(phrase) = parser.parse_query(&format!("\"{literal}\"")) {
                if cjk_query && !self.uses_v4_tokenizers() {
                    // Schema 3 keeps mixed scripts in one plain token.
                    required.push(phrase);
                } else {
                    clauses.push((
                        Occur::Should,
                        Box::new(BoostQuery::new(phrase, PHRASE_BOOST)),
                    ));
                }
            }
        }
        let matches: Box<dyn Query> = if self.uses_v4_tokenizers() && required.len() > 1 {
            Box::new(DisjunctionMaxQuery::new(required))
        } else {
            Box::new(BooleanQuery::union(required))
        };
        clauses.push((Occur::Must, matches));
        if !include_domains.is_empty() {
            clauses.push((
                Occur::Must,
                Box::new(ConstScoreQuery::new(
                    self.domain_query(include_domains)?,
                    0.0,
                )),
            ));
        }
        if !exclude_domains.is_empty() {
            clauses.push((Occur::MustNot, self.domain_query(exclude_domains)?));
        }
        if let Some(after) = options.indexed_after {
            if self.fields.v4.is_none() {
                return Err(format!(
                    "filtering by index time needs RustXNG schema {SCHEMA_VERSION}; migrate the index"
                ));
            }
            let recent = RangeQuery::new(
                Bound::Included(Term::from_field_u64(self.fields.indexed_at, after)),
                Bound::Unbounded,
            );
            clauses.push((
                Occur::Must,
                Box::new(ConstScoreQuery::new(Box::new(recent), 0.0)),
            ));
        }
        if let Some(urls) = urls
            && let Some(filter) = self.url_filter(&searcher, urls)?
        {
            clauses.push((
                Occur::Must,
                Box::new(ConstScoreQuery::new(Box::new(filter), 0.0)),
            ));
        }
        let query = BooleanQuery::new(clauses);
        // Always rerank the same prefix before slicing, including across page boundaries.
        // A single name can match a whole family of short member pages before
        // the longer headings of the standalone article and its translations.
        let plain_name = strict && !question && words[0].is_ascii() && is_plain_query(trimmed);
        let window_size = if plain_name && words.len() == 1 {
            2 * RERANK_WINDOW
        } else {
            RERANK_WINDOW
        };
        let graph = if use_local_signals && range.start < window_size {
            self.graph.load()
        } else {
            None
        };
        // Long questions can check a short lead in addition to the heading.
        // Keep the larger window for a named reference or graph reranking.
        let use_lead = question && identifiers.is_empty();
        let decimal = if use_lead {
            references::dotted_number(trimmed)
        } else {
            None
        };
        let candidates = if use_lead && graph.is_none() && decimal.is_none() {
            64
        } else {
            window_size
        };
        let references = range.start < candidates && (question || plain_name);
        let (offset, count) = if graph.is_some() || references {
            (0, range.end.max(candidates))
        } else {
            (range.start, limit)
        };
        let window = TopDocs::with_limit(count).and_offset(offset);
        let top = if options.prefer_recent && self.fields.v4.is_some() {
            searcher.search(&query, &window.tweak_score(recency_boost(indexed_now())))
        } else {
            searcher.search(&query, &window.order_by_score())
        }
        .map_err(|error| format!("search: {error}"))?;
        let mut hits = Vec::new();
        for (score, address) in top {
            let document: TantivyDocument = searcher
                .doc(address)
                .map_err(|error| format!("doc: {error}"))?;
            hits.push(self.hit(&document, score));
        }
        if graph.is_some() || references {
            let end = hits.len().min(candidates);
            if references {
                if use_lead {
                    boost_visible_terms(&mut hits[..end], &words, decimal);
                }
                rank_references(&mut hits[..end], &words, &identifiers, trimmed);
            }
            if let Some(graph) = &graph {
                graph.rerank(&mut hits[..end], &words);
            }
            hits.truncate(range.end);
            hits.drain(..range.start.min(hits.len()));
        }
        Ok(hits)
    }

    fn hit(&self, document: &TantivyDocument, score: f32) -> Hit {
        let text = |field: Field| {
            document
                .get_first(field)
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_default()
        };
        Hit {
            url: text(self.fields.url),
            title: text(self.fields.title),
            snippet: text(self.fields.snippet),
            score,
            semantic: None,
        }
    }

    fn word_query(&self, word: &str, cjk_query: bool) -> Box<dyn Query> {
        let literal = self.literal_word_query(word, cjk_query);
        let Some(groups) = japanese_groups(word) else {
            return literal;
        };
        let parts = groups
            .iter()
            .map(|part| self.literal_word_query(part, true))
            .collect();
        let segmented = BooleanQuery::intersection(parts);
        Box::new(BooleanQuery::union(vec![
            literal,
            Box::new(BoostQuery::new(Box::new(segmented), 3.0)),
        ]))
    }

    fn literal_word_query(&self, word: &str, cjk_query: bool) -> Box<dyn Query> {
        let fields = [
            (self.fields.title, TITLE_BOOST),
            (self.fields.body, 1.0),
            (self.fields.url_text, URL_BOOST),
        ];
        if !self.uses_bigrams(word) || word.chars().count() < 2 {
            let plain = term_in_fields(word, &fields);
            if !cjk_query || has_cjk(word) || self.uses_v4_tokenizers() {
                return plain;
            }
            // Schema 3 retains words such as `Rustの所有権` as one token.
            let mixed = mixed_script::MixedScriptQuery::new(word, self.fields.title);
            let mut variants = vec![plain];
            let extra_cjk = "[\u{1100}-\u{11ff}\u{3130}-\u{318f}\u{ac00}-\u{d7a3}\u{f900}-\u{faff}\u{20000}-\u{2a6df}]";
            let literal = regex::escape(word);
            let pattern = format!("({extra_cjk}+{literal}({extra_cjk}.*)?|{literal}{extra_cjk}.*)");
            for (field, boost) in &fields[..2] {
                let query = mixed.for_field(*field);
                variants.push(Box::new(BoostQuery::new(Box::new(query), *boost)));
                if let Ok(query) = RegexQuery::from_pattern(&pattern, *field) {
                    variants.push(Box::new(BoostQuery::new(Box::new(query), *boost)));
                }
            }
            return Box::new(BooleanQuery::union(variants));
        }
        let sequence = query::bigrams(word);
        let mut grams: Vec<&String> = Vec::new();
        for gram in &sequence {
            if !grams.contains(&gram) {
                grams.push(gram);
            }
        }
        let needed = required_matches(grams.len());
        let fields = [
            (self.fields.title_ja, TITLE_BOOST),
            (self.fields.body_ja, 1.0),
        ];
        let terms = grams
            .iter()
            .map(|gram| term_in_fields(gram, &fields))
            .collect();
        let scattered: Box<dyn Query> = Box::new(
            BooleanQuery::union_with_minimum_required_clauses(terms, needed),
        );
        // The bigram positions of schema 3 cannot express a phrase.
        if !self.uses_v4_tokenizers() || sequence.len() < 2 {
            return scattered;
        }
        // Unscaled, a long term would outweigh a rare exact word because it
        // scores once per bigram.
        let weight = query::word_count(word) as f32 / sequence.len() as f32;
        let mut clauses: Vec<(Occur, Box<dyn Query>)> =
            vec![(Occur::Must, Box::new(BoostQuery::new(scattered, weight)))];
        for (field, boost) in fields {
            let terms = sequence
                .iter()
                .map(|gram| Term::from_field_text(field, gram))
                .collect();
            clauses.push((
                Occur::Should,
                Box::new(BoostQuery::new(
                    Box::new(PhraseQuery::new(terms)),
                    boost * weight * CJK_PROXIMITY_BOOST,
                )),
            ));
        }
        Box::new(BooleanQuery::new(clauses))
    }

    /// Whether the bigram fields hold text from this script.
    fn uses_bigrams(&self, text: &str) -> bool {
        if self.uses_v4_tokenizers() {
            tokenizer::has_bigrams(text)
        } else {
            has_cjk(text)
        }
    }

    fn domain_query(&self, domains: &[String]) -> Result<Box<dyn Query>, String> {
        let mut queries: Vec<Box<dyn Query>> = Vec::new();
        for domain in domains {
            let Some(domain) = canonical_domain_key(domain) else {
                continue;
            };
            let is_dns = matches!(domain, url::Host::Domain(_));
            let domain = domain.to_string();
            if let Some(FieldsV4 { domains, .. }) = self.fields.v4 {
                queries.push(Box::new(TermQuery::new(
                    Term::from_field_text(domains, &domain),
                    IndexRecordOption::Basic,
                )));
                continue;
            }
            let prefix = if is_dns { r"([^/@:]+\.)?" } else { "" };
            let dot = if is_dns { r"\.?" } else { "" };
            let pattern = format!(
                "https?://{prefix}{}{dot}(:[0-9]+)?([/?#].*)?",
                regex::escape(&domain),
            );
            let query = RegexQuery::from_pattern(&pattern, self.fields.url)
                .map_err(|error| format!("domain filter: {error}"))?;
            queries.push(Box::new(query));
        }
        Ok(Box::new(BooleanQuery::union(queries)))
    }
}

fn check_url_size(url: &str) -> Result<(), String> {
    if url.len() > MAX_INDEX_URL_BYTES {
        return Err(format!("index URL exceeds {MAX_INDEX_URL_BYTES} bytes"));
    }
    Ok(())
}

fn check_query_size(query: &str) -> Result<(), String> {
    if query.len() > MAX_QUERY_BYTES {
        return Err(format!(
            "local search query exceeds {MAX_QUERY_BYTES} bytes"
        ));
    }
    Ok(())
}

/// Scales scores by up to [`RECENCY_BOOST`], less the older a page is.
fn recency_boost(
    now: u64,
) -> impl Fn(&SegmentReader) -> Box<dyn Fn(DocId, Score) -> Score> + Send + Sync + 'static {
    move |segment| {
        let Ok(column) = segment.fast_fields().u64(INDEXED_AT) else {
            return Box::new(|_, score| score);
        };
        Box::new(move |document, score| {
            let indexed_at = column.first(document).unwrap_or_default();
            // Whole days keep repeated searches stable.
            let days = (now.saturating_sub(indexed_at) / 86_400) as f32;
            score * (1.0 + RECENCY_BOOST * RECENCY_HALF_DAYS / (RECENCY_HALF_DAYS + days))
        })
    }
}

fn is_plain_query(query: &str) -> bool {
    query.split_whitespace().all(|word| {
        word.chars().all(char::is_alphanumeric)
            && !["AND", "OR", "NOT", "without", "except"]
                .iter()
                .any(|operator| word.eq_ignore_ascii_case(operator))
    })
}

/// Split on grammatical particles, keeping adjacent nouns together. Requiring
/// every group prevents a match on a single noun from widening a short query.
fn japanese_groups(word: &str) -> Option<Vec<String>> {
    const PARTICLES: &[&str] = &[
        "の",
        "は",
        "が",
        "を",
        "と",
        "に",
        "へ",
        "で",
        "から",
        "まで",
        "や",
        "より",
        "について",
    ];
    if !word.chars().any(|c| ('ぁ'..='ゖ').contains(&c)) {
        return None;
    }
    let mut groups = Vec::new();
    let mut compound = String::new();
    for token in tiniestsegmenter::tokenize(word) {
        if PARTICLES.contains(&token) {
            if !compound.is_empty() {
                groups.push(std::mem::take(&mut compound));
            }
        } else {
            compound.push_str(token);
        }
    }
    if !compound.is_empty() {
        groups.push(compound);
    }
    if groups.len() < 2 || groups.iter().any(|part| part.chars().count() < 2) {
        return None;
    }
    Some(groups)
}

/// Seconds since the Unix epoch, the index time stored per document.
fn indexed_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Words too common to say anything about the topic of a query.
const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "did", "do", "does", "for", "from", "has",
    "have", "how", "in", "is", "it", "its", "many", "most", "much", "of", "on", "or", "that",
    "the", "their", "there", "this", "to", "was", "were", "what", "when", "where", "which", "who",
    "whom", "whose", "why", "will", "with",
];

/// The distinct plain words of a query that carry meaning.
fn content_words(query: &str) -> Vec<String> {
    let mut separated = String::new();
    let mut previous_script = None;
    for ch in query.chars() {
        if ch.is_alphanumeric() {
            let cjk = is_cjk(ch);
            if previous_script.is_some_and(|previous| previous != cjk) {
                separated.push(' ');
            }
            separated.extend(ch.to_lowercase());
            previous_script = Some(cjk);
        } else {
            separated.push(' ');
            previous_script = None;
        }
    }
    let mut words = Vec::new();
    let mut seen = HashSet::new();
    for word in separated.split_whitespace() {
        if seen.insert(word) {
            words.push(word.to_string());
            if words.len() > query::MAX_QUERY_TERMS + STOP_WORDS.len() {
                break;
            }
        }
    }
    if words.len() > 1
        && words
            .iter()
            .any(|word| !STOP_WORDS.contains(&word.as_str()))
    {
        words.retain(|word| !STOP_WORDS.contains(&word.as_str()));
    }
    words
}

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x1100..=0x11ff | 0x3040..=0x30ff | 0x3130..=0x318f | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0x20000..=0x2a6df)
}

fn term_in_fields(term: &str, fields: &[(Field, f32)]) -> Box<dyn Query> {
    let queries = fields
        .iter()
        .map(|&(field, boost)| {
            let query = TermQuery::new(
                Term::from_field_text(field, term),
                IndexRecordOption::WithFreqs,
            );
            Box::new(BoostQuery::new(Box::new(query), boost)) as Box<dyn Query>
        })
        .collect();
    Box::new(BooleanQuery::union(queries))
}

/// How many of `count` content words a page has to contain: all of one or two,
/// then about three out of five.
fn required_matches(count: usize) -> usize {
    match count {
        0 | 1 => count,
        2 => 2,
        _ => (count * 3).div_ceil(5),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tantivy::schema::{STORED, STRING, Schema};
    use tempfile::TempDir;

    fn temp_index() -> (TempDir, LocalIndex) {
        let dir = TempDir::new().unwrap();
        let index = LocalIndex::open_for_write(dir.path()).unwrap();
        (dir, index)
    }

    #[test]
    fn a_reader_does_not_create_the_directory() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("index-data");
        assert!(
            LocalIndex::open(&missing).is_err(),
            "a missing index is an error"
        );
        assert!(!missing.exists(), "the reader must not create it");
        // The writer creates it on demand.
        let index = LocalIndex::open_for_write(&missing).unwrap();
        index.commit().unwrap();
        assert!(missing.exists());
    }

    #[test]
    fn commits_survive_a_reader_that_keeps_opening_the_metadata() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (dir, index) = temp_index();
        index.commit().unwrap();
        let metadata = dir.path().join("meta.json");
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let open = File::open(&metadata);
                    std::thread::sleep(Duration::from_millis(5));
                    drop(open);
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let results: Vec<_> = (0..20)
                .map(|number| {
                    index.upsert_page(&Page {
                        url: &format!("https://example.com/{number}"),
                        title: "Needle",
                        body: "needle",
                        lang: "en",
                        snippet: "",
                    })
                })
                .collect();
            done.store(true, Ordering::Relaxed);
            assert!(results.iter().all(Result::is_ok), "{results:?}");
        });
        assert_eq!(index.urls().unwrap().len(), 20);
    }

    #[test]
    fn korean_particles_are_searchable_by_bigrams() {
        let (_dir, index) = temp_index();
        index
            .add(&Page {
                url: "https://example.com/korean",
                title: "러스트",
                body: "러스트 기반의 메타 검색엔진은 빠릅니다 Rust검색엔진",
                lang: "ko",
                snippet: "",
            })
            .unwrap();
        index.commit().unwrap();
        for query in ["검색엔진", "메타 검색", "Rust검색엔진", "Rust 검색엔진"] {
            assert_eq!(
                index.search(query, 5).unwrap()[0].url,
                "https://example.com/korean"
            );
        }
    }

    #[test]
    fn indexes_and_finds_english_pages() {
        let (_dir, index) = temp_index();
        index
            .add(&Page {
                url: "https://tokio.rs/tokio/tutorial",
                title: "Tutorial",
                body: "async runtime for rust with tasks and futures",
                lang: "en",
                snippet: "",
            })
            .unwrap();
        index
            .add(&Page {
                url: "https://example.com/other",
                title: "Other",
                body: "nothing to do with the query",
                lang: "en",
                snippet: "",
            })
            .unwrap();
        index.commit().unwrap();
        assert_eq!(index.document_count(), 2);
        let hits = index.search("async runtime rust", 5).unwrap();
        assert_eq!(hits[0].url, "https://tokio.rs/tokio/tutorial");
    }

    #[test]
    fn a_long_question_does_not_match_pages_that_share_only_common_words() {
        let (_dir, index) = temp_index();
        for (url, title, body) in [
            (
                "https://docs.example/rust-book",
                "Ownership in Rust",
                "the rules of ownership and borrowing decide how memory is moved",
            ),
            (
                "https://docs.example/unrelated",
                "Unrelated page",
                "this is the page of the most common words that were in the year",
            ),
        ] {
            index
                .add(&Page {
                    url,
                    title,
                    body,
                    lang: "en",
                    snippet: "",
                })
                .unwrap();
        }
        index.commit().unwrap();
        let off_topic = index
            .search(
                "Who holds the all-time record for the most wins in the album of the year category?",
                10,
            )
            .unwrap();
        assert!(
            off_topic.is_empty(),
            "common words alone must not match: {off_topic:?}"
        );
        let on_topic = index
            .search("what are the rules of ownership and borrowing in rust", 10)
            .unwrap();
        assert_eq!(on_topic[0].url, "https://docs.example/rust-book");
        assert_eq!(required_matches(5), 3);
        assert_eq!(
            content_words("The Rust, the rust!"),
            vec!["rust".to_string()]
        );
    }

    #[test]
    fn loose_search_finds_a_page_that_holds_only_some_of_the_words() {
        let (_dir, index) = temp_index();
        index
            .add(&Page {
                url: "https://en.wikipedia.org/wiki/Grammy_Award_for_Album_of_the_Year",
                title: "Grammy Award for Album of the Year",
                body: "The award goes to the artists whose album won; Taylor Swift holds the record.",
                lang: "en",
                snippet: "",
            })
            .unwrap();
        index.commit().unwrap();
        let question = "Which artist has the record for most Grammy wins in album of the year, and which engineer";
        assert!(index.search(question, 5).unwrap().is_empty());
        let loose = index.search_loose(question, 5).unwrap();
        assert_eq!(loose.len(), 1);
        assert!(loose[0].url.ends_with("Album_of_the_Year"));
    }

    #[test]
    fn indexes_and_finds_japanese_pages() {
        let (_dir, index) = temp_index();
        index
            .add(&Page {
                url: "https://www.gsi.go.jp/",
                title: "国土地理院",
                body: "地図と測量の情報を提供しています",
                lang: "ja",
                snippet: "",
            })
            .unwrap();
        index.commit().unwrap();
        let hits = index.search("国土地理院 地図", 5).unwrap();
        assert_eq!(hits[0].url, "https://www.gsi.go.jp/");
    }

    fn page<'a>(url: &'a str, title: &'a str, body: &'a str) -> Page<'a> {
        Page {
            url,
            title,
            body,
            lang: "en",
            snippet: "",
        }
    }

    #[test]
    fn questions_about_a_named_type_rank_its_reference_before_incidental_members() {
        let (_dir, index) = temp_index();
        let reference = "https://manual.example/en/DrawSurface";
        let member = "https://manual.example/en/DrawSurface/clear";
        for candidate in [
            page(reference, "DrawSurface", "The drawable area of an image."),
            page(member, "DrawSurface.clear()", "Clear a pixel buffer."),
        ] {
            index.add(&candidate).unwrap();
        }
        index.commit().unwrap();

        let query = "DrawSurface が描画する pixel buffer の用途";
        assert_eq!(index.search(query, 1).unwrap()[0].url, reference);
        assert_eq!(
            index.search_range(query, 1..2, &[], &[], false).unwrap()[0].url,
            member
        );
    }

    #[test]
    fn explicit_codes_and_compounds_find_their_reference_in_long_questions() {
        let (_dir, index) = temp_index();
        for candidate in [
            page(
                "https://manual.example/protocol/781",
                "781 Invalid Credentials",
                "A client supplied the wrong credentials.",
            ),
            page(
                "https://manual.example/protocol/721",
                "781 example",
                "Details of only a nearby code.",
            ),
            page(
                "https://manual.example/ui/border-spacing",
                "border-spacing property",
                "Gaps between table cells.",
            ),
            page(
                "https://manual.example/ui/border-radius",
                "border-radius property",
                "Spacing an unrelated object.",
            ),
        ] {
            index.add(&candidate).unwrap();
        }
        index.commit().unwrap();
        for (query, leaf) in [
            ("How do I handle protocol 781 on a failed login?", "/781"),
            (
                "How does border-spacing control layout inside tables?",
                "/border-spacing",
            ),
        ] {
            let hits = index.search(query, 10).unwrap();
            assert_eq!(hits.len(), 1, "{query}: {hits:?}");
            assert!(hits[0].url.ends_with(leaf));
            assert!(
                index
                    .search_filtered(query, 10, &[], &["manual.example".into()], false)
                    .unwrap()
                    .is_empty()
            );
        }
        for query in [
            "How do I handle system 781 on a failed login?",
            "What are the access rules in protocol 781 versus 721?",
        ] {
            assert!(index.search(query, 10).unwrap().is_empty());
        }
    }

    #[test]
    fn reference_promotions_require_matching_qualifiers_and_code_context() {
        let (_dir, index) = temp_index();
        let code = "https://manual.example/protocol/781";
        let method = "https://manual.example/DrawSurface/clear";
        for candidate in [
            page(
                code,
                "781 Invalid Credentials",
                "Client supplied wrong credentials.",
            ),
            page(
                "https://manual.example/volume/781",
                "781 chapters on handling protocol violations on failed login",
                "A common failure in handling retries.",
            ),
            page(method, "DrawSurface.clear()", "Remove content from image."),
            page(
                "https://manual.example/attributes/clear?owner=DrawSurface",
                "clear() — DrawSurface",
                "How do I call DrawSurface.clear for a drawing area?",
            ),
        ] {
            index.add(&candidate).unwrap();
        }
        index.commit().unwrap();

        for (question, expected) in [
            ("How do I handle protocol 781 on a failed login?", code),
            (
                "How do I call DrawSurface.clear for a drawing area?",
                method,
            ),
        ] {
            assert_eq!(index.search(question, 1).unwrap()[0].url, expected);
        }
    }

    #[test]
    fn reference_heading_beats_members_and_partial_matches_before_pagination() {
        let (_dir, index) = temp_index();
        let exact = "https://manual.example/lib/buffer.html";
        for candidate in [
            page(
                exact,
                "buffer — Working with binary storage and streams — Manual",
                "A handbook for the standard library.",
            ),
            page(
                "https://web.example/member/buffer",
                "Widget: buffer property",
                "buffer",
            ),
            page(
                "https://lang.example/ch12-binary-storage-streams",
                "Binary storage streams",
                "binary storage streams",
            ),
        ] {
            index.add(&candidate).unwrap();
        }
        index.commit().unwrap();
        for query in ["buffer", "buffer binary storage streams"] {
            let all = index.search(query, 10).unwrap();
            assert_eq!(all[0].url, exact, "{query}: {all:?}");
            assert_eq!(index.search(query, 1).unwrap()[0].url, exact);
            assert_eq!(
                index.search_range(query, 1..2, &[], &[], false).unwrap()[0].url,
                all[1].url
            );
        }
    }

    #[test]
    fn a_short_topic_in_the_title_can_have_a_more_informative_lead() {
        let reference = "https://example.test/rollover";
        let pages = [
            page(
                "https://example.test/log",
                "ログ管理 設定",
                "記録の閲覧。既定の保存場所を設定できます。",
            ),
            page(
                reference,
                "記録の整理",
                "ログ管理で保存場所の設定と使用量を確認します。",
            ),
        ];
        let hits = LocalIndex::rank_snapshot("ログ管理 保存場所 使用量 設定", &pages).unwrap();
        assert_eq!(hits[0].url, reference);
    }

    #[test]
    fn a_version_is_stronger_than_its_digits_in_unrelated_places() {
        let reference = "https://example.test/releases";
        let pages = [
            page(
                "https://example.test/3/tracing",
                "Bridge tracing",
                "Change 3 fixed 8 bugs.",
            ),
            page(
                reference,
                "Bridge changes",
                "The tracing option was added in 3.8.",
            ),
        ];
        let hits = LocalIndex::rank_snapshot("Bridge 3.8 tracing", &pages).unwrap();
        assert_eq!(hits[0].url, reference, "{hits:?}");
    }

    #[test]
    fn an_unrelated_compound_cannot_stand_in_for_a_named_symbol() {
        let pages = [
            page(
                "https://guide.example/cache_all_items",
                "cache_all_items",
                "Cache every item.",
            ),
            page(
                "https://guide.example/cache_items",
                "cache_items",
                "Cache selected results.",
            ),
        ];
        let hits =
            LocalIndex::rank_snapshot("cache_items の timeout で結果の再利用を有効にする", &pages)
                .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].url.ends_with("cache_items"));
    }

    #[test]
    fn an_adjacent_member_name_beats_a_later_context_word() {
        let pages = [
            page(
                "https://guide.example/TraceStore/status",
                "TraceStore: status()",
                "Inspect status.",
            ),
            page(
                "https://guide.example/TraceStore/read",
                "TraceStore: read()",
                "Load trace data.",
            ),
        ];
        let hits =
            LocalIndex::rank_snapshot("TraceStore read when status changes", &pages).unwrap();
        assert!(hits[0].url.ends_with("/read"), "{hits:?}");
    }

    #[test]
    fn matching_all_bigrams_is_not_a_complete_word_in_the_snippet() {
        let article = |url, snippet| Page {
            snippet,
            ..page(url, "通信", "通信 ネットワーク 設定")
        };
        let pages = [
            article(
                "https://docs.example/general",
                "通信 ネット通販 アートワーク 設定",
            ),
            article("https://docs.example/network", "通信 ネットワーク 設定"),
        ];
        let hits = LocalIndex::rank_snapshot("通信 ネットワーク 設定", &pages).unwrap();
        assert!(hits[0].url.ends_with("/network"));
    }

    #[test]
    fn comparing_members_of_a_named_type_surfaces_both_members() {
        let pages = [
            page(
                "https://guide.example/SampleGroup/choose",
                "SampleGroup: choose()",
                "Select a single item.",
            ),
            page(
                "https://guide.example/SampleGroup/chooseAll",
                "SampleGroup: chooseAll()",
                "Select every item.",
            ),
            page(
                "https://guide.example/SampleGroup",
                "SampleGroup",
                "A collection of items.",
            ),
            page(
                "https://guide.example/other/choose",
                "Other: choose()",
                "SampleGroup can do this too.",
            ),
        ];
        let hits =
            LocalIndex::rank_snapshot("Compare SampleGroup choose with chooseAll", &pages).unwrap();
        assert!(
            hits[..2]
                .iter()
                .all(|hit| hit.url.contains("/SampleGroup/"))
        );
    }

    #[test]
    fn a_named_method_outranks_mentions_in_a_mixed_question() {
        let reference = "https://guide.example/ja/Archive/writeEntry";
        let pages = [
            page(
                reference,
                "Archive: writeEntry() メソッド",
                "項目を書き込みます。",
            ),
            page(
                "https://guide.example/ja/Archive/options",
                "Archive options",
                "writeEntry の options で指定できる設定。",
            ),
        ];
        let hits = LocalIndex::rank_snapshot("writeEntry の options と設定", &pages).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, reference);
    }

    #[test]
    fn a_named_type_beats_a_method_with_different_case() {
        let reference = "https://manual.example/CacheEntry";
        let pages = [
            page(
                "https://manual.example/Reply/cacheEntry",
                "Reply: cacheEntry() method",
                "The reply provides cacheEntry retrieval options.",
            ),
            page(reference, "CacheEntry", "Retrieval depends on options."),
        ];
        let hits = LocalIndex::rank_snapshot("CacheEntry retrieval options", &pages).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, reference);
    }

    #[test]
    fn reranked_windows_stay_stable_and_respect_the_selected_pages() {
        let (_dir, index) = temp_index();
        let mut allowed = HashSet::new();
        for i in 0..320 {
            let path = format!("https://questions.example/parts/{i}");
            if i % 10 != 0 {
                allowed.insert(path.clone());
            }
            index
                .add(&page(
                    &path,
                    &format!("Network drive {i}"),
                    "sync a network drive with credentials over a local connection",
                ))
                .unwrap();
        }
        for host in ["outside.example", "blocked.example"] {
            let url = format!("https://{host}/protocol/781");
            if host.starts_with("blocked") {
                allowed.insert(url.clone());
            }
            index
                .add(&page(
                    &url,
                    "781 protocol",
                    "sync network drive with credentials",
                ))
                .unwrap();
        }
        index.commit().unwrap();

        let allowed = Arc::new(allowed);
        for query in [
            "network",
            "network drive sync",
            "network drive sync protocol 781",
        ] {
            let retrieve = |range| {
                index
                    .search_scoped_range(
                        query,
                        range,
                        &[],
                        &["blocked.example".into()],
                        false,
                        Some(&allowed),
                    )
                    .unwrap()
            };
            let all = retrieve(0..350);
            assert_eq!(all.len(), 288);
            assert!(
                all.iter()
                    .all(|h| allowed.contains(&h.url) && h.url.contains("questions.example"))
            );
            for range in [
                0..1,
                58..69,
                64..70,
                110..130,
                128..144,
                244..265,
                256..288,
                288..288,
            ] {
                assert_eq!(retrieve(range.clone()), all[range]);
            }
        }
    }

    #[test]
    fn both_reference_editions_survive_a_large_list_of_members() {
        let (_dir, index) = temp_index();
        for i in 0..64 {
            index
                .add(&page(
                    &format!("https://api.example/queue/item{i}"),
                    &format!("Queue.item{i}"),
                    "Queue",
                ))
                .unwrap();
        }
        let editions = [
            (
                "https://manual.example/en/queue.html",
                "Queue — Ordered work",
            ),
            (
                "https://manual.example/ja/queue.html",
                "Queue --- 順序付きの作業",
            ),
        ];
        for (url, title) in editions {
            index.add(&page(url, title, "Queue")).unwrap();
        }
        index.commit().unwrap();

        let hits = index.search("queue", 2).unwrap();
        for (url, _) in editions {
            assert!(hits.iter().any(|hit| hit.url == url), "{hits:?}");
        }
        let next = index.search_range("queue", 2..66, &[], &[], false).unwrap();
        assert_eq!(next.len(), 64);
        assert!(next.iter().all(|hit| hit.url.contains("api.example")));
    }

    #[test]
    fn a_short_name_finds_both_editions_beyond_a_crowded_member_list() {
        let (_dir, index) = temp_index();
        for i in 0..160 {
            index
                .add(&page(
                    &format!("https://api.example/parcel/entry{i}"),
                    &format!("Parcel.entry{i}"),
                    "Parcel",
                ))
                .unwrap();
        }
        for (lang, title) in [
            ("en", "Parcel — Sending a package to another country"),
            ("ja", "Parcel --- 海外に小包を発送する方法"),
        ] {
            index
                .add(&page(
                    &format!("https://guide.example/{lang}/parcel.html"),
                    title,
                    "Parcel",
                ))
                .unwrap();
        }
        index.commit().unwrap();

        let hits = index.search("parcel", 2).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(
            hits.iter().all(|hit| hit.url.ends_with("/parcel.html")),
            "{hits:?}"
        );
        let all = index.search("parcel", 200).unwrap();
        assert_eq!(
            index
                .search_range("parcel", 127..162, &[], &[], false)
                .unwrap(),
            all[127..]
        );
    }

    #[test]
    fn a_name_and_a_translated_topic_prefer_the_standalone_heading() {
        let pages = [
            page(
                "https://manual.example/store.html",
                "store --- 記憶域を構成する方法",
                "データを管理します。",
            ),
            page(
                "https://manual.example/store.entry.html",
                "store.entry --- 記憶域",
                "store.entry は store 記憶域の一部です。",
            ),
        ];
        let hits = LocalIndex::rank_snapshot("store 記憶域", &pages).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, pages[0].url);
    }

    #[test]
    fn translated_headings_with_ascii_punctuation_keep_the_same_signal() {
        let words = vec!["buffer".to_owned()];
        let hit = |title: &str, url: &str| Hit {
            url: url.into(),
            title: title.into(),
            snippet: String::new(),
            score: 1.,
            semantic: None,
        };
        let url = "https://manual.example/lib/buffer.html";
        let mut hits = [
            hit("buffer — A reusable type", url),
            hit("buffer --- 再利用可能な型", url),
            hit("buffer — A reusable type", "https://manual.example/member"),
            hit("buffered --- 別の型", url),
        ];
        rank_references(&mut hits, &words, &HashSet::new(), "buffer");
        assert_eq!(hits[0].score, hits[1].score);
        assert!(hits[1].score > hits[2].score);
        assert_eq!(hits[2].score, hits[3].score);
    }

    #[test]
    fn a_title_match_beats_a_body_mention() {
        let (_dir, index) = temp_index();
        index
            .add(&page(
                "https://a.example/body",
                "Unrelated notes",
                "we sometimes talk about tantivy indexing in passing",
            ))
            .unwrap();
        index
            .add(&page(
                "https://b.example/title",
                "Tantivy indexing guide",
                "a guide",
            ))
            .unwrap();
        index.commit().unwrap();
        let hits = index.search("tantivy indexing", 5).unwrap();
        assert_eq!(hits[0].url, "https://b.example/title");
    }

    #[test]
    fn the_words_of_the_url_count() {
        let (_dir, index) = temp_index();
        index
            .add(&page("https://example.com/misc", "Page", "generic text"))
            .unwrap();
        index
            .add(&page(
                "https://docs.rs/serde-json/latest",
                "Page",
                "generic text",
            ))
            .unwrap();
        index.commit().unwrap();
        let hits = index.search("serde json", 5).unwrap();
        assert_eq!(hits[0].url, "https://docs.rs/serde-json/latest");
    }

    #[test]
    fn the_whole_phrase_outranks_scattered_words() {
        let (_dir, index) = temp_index();
        index
            .add(&page(
                "https://a.example/scattered",
                "Notes",
                "dict is a type. the get of other things. method names vary",
            ))
            .unwrap();
        index
            .add(&page(
                "https://b.example/phrase",
                "Notes",
                "use the dict get method to read a key safely",
            ))
            .unwrap();
        index.commit().unwrap();
        let hits = index.search("dict get method", 5).unwrap();
        assert_eq!(hits[0].url, "https://b.example/phrase");
    }

    #[test]
    fn the_lead_of_an_answer_can_outweigh_a_generic_heading() {
        let reference = "https://manual.example/key";
        let pages = [
            page(
                "https://manual.example/drive",
                "Network drives",
                "A network drive requires a password to access disk space.",
            ),
            page(
                reference,
                "Remote sync",
                "Sync the network drive with your password.",
            ),
        ];
        let hits = LocalIndex::rank_snapshot("How to sync a network drive with a password", &pages)
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, reference);
    }

    #[test]
    fn a_heading_covering_the_question_beats_words_scattered_across_a_lead() {
        let pages = [
            page(
                "https://manual.example/render",
                "Processing multiple image formats",
                "Which format should I choose?",
            ),
            page(
                "https://api.example/image",
                "image",
                "An image format intended for multiple graphics applications.",
            ),
        ];
        let hits = LocalIndex::rank_snapshot("image format multiple", &pages).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, pages[0].url);
    }

    #[test]
    fn a_lead_that_distinguishes_one_result_beats_repeated_generic_terms() {
        let mut pages = vec![page(
            "https://travel.example/safari/trip",
            "An evening safari trip",
            "See desert elephants on this evening wildlife safari.",
        )];
        let urls: Vec<_> = (0..12)
            .map(|i| format!("https://travel.example/safari/{i}"))
            .collect();
        for url in &urls {
            pages.push(Page {
                snippet: "Wildlife safari destinations in the desert.",
                ..page(
                    url,
                    "Safari",
                    "Wildlife safari destinations in the desert, including elephants.",
                )
            });
        }
        let hits = LocalIndex::rank_snapshot("wildlife safari desert elephants", &pages).unwrap();
        assert_eq!(hits[0].url, pages[0].url);
    }

    #[test]
    fn complete_body_evidence_can_beat_a_partial_title_match() {
        let pages = [
            page(
                "https://guide.example/birds",
                "Waterfowl guide",
                "Cranes in winter migrate south to visit small islands.",
            ),
            page(
                "https://guide.example/centre",
                "Cranes",
                "Cranes in winter. Visit the information centre.",
            ),
        ];
        let hits = LocalIndex::rank_snapshot("cranes visit islands in winter", &pages).unwrap();
        assert_eq!(hits[0].url, pages[0].url);
    }

    #[test]
    fn a_decimal_in_the_lead_must_match_the_whole_number() {
        let pages = [
            page(
                "https://guide.example/writer",
                "Nova file formats",
                "Nova 1.6 added the binary archive format.",
            ),
            page(
                "https://guide.example/reader",
                "Nova archive formats",
                "Nova 1.60 includes six formats, including a binary archive.",
            ),
        ];
        for query in [
            "Nova 1.6 binary archive",
            "Nova 1.6 binary archive compression",
        ] {
            let hits = LocalIndex::rank_snapshot(query, &pages).unwrap();
            assert_eq!(hits[0].url, pages[0].url);
        }
    }

    #[test]
    fn a_version_must_match_all_components_in_the_heading_or_lead() {
        let reference = page(
            "https://guide.example/reference",
            "Nova file formats",
            "Added the binary archive format in Nova 1.6.",
        );
        for (title, body) in [
            (
                "Nova archive formats",
                "Nova 2.1.6 added the binary archive format.",
            ),
            ("Nova binary archive 1.6.3", "A general guide."),
        ] {
            let pages = [page("https://guide.example/other", title, body), reference];
            let hits = LocalIndex::rank_snapshot("Nova 1.6 binary archive", &pages).unwrap();
            assert_eq!(hits[0].url, reference.url, "{hits:?}");
        }
    }

    #[test]
    fn a_version_number_without_the_requested_name_cannot_outweigh_the_topic() {
        let pages = [
            page(
                "https://guide.example/atlas",
                "Atlas の図版",
                "Nova の図版と記号について調べる。版は 1.5 以降に対応する。",
            ),
            page(
                "https://guide.example/glossary",
                "Nova の図版",
                "Nova 1.6 の図版と記号を調べる。",
            ),
        ];
        let hits =
            LocalIndex::rank_snapshot("Nova 1.6 の Atlas で図版の記号を調べる", &pages).unwrap();
        assert_eq!(hits[0].url, pages[0].url);
    }

    #[test]
    fn a_code_heading_beats_a_partial_name_in_another_heading() {
        let reference = "https://manual.example/badge";
        let pages = [
            page(
                "https://manual.example/status-badge",
                "`<status-badge>` element",
                "Use this element to show a status badge.",
            ),
            page(
                reference,
                "`<badge>` element",
                "Use this element to show a badge with a status.",
            ),
        ];
        let hits =
            LocalIndex::rank_snapshot("How do I use the badge element to show status?", &pages)
                .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, reference);
    }

    #[test]
    fn a_title_made_only_of_stop_words_remains_searchable() {
        let (_dir, index) = temp_index();
        index
            .add(&page("https://example.com/band", "The Who", "Band history"))
            .unwrap();
        index.commit().unwrap();
        let hits = index.search("The Who", 5).unwrap();
        assert_eq!(hits[0].url, "https://example.com/band");
    }

    #[test]
    fn hits_carry_a_snippet_from_the_body() {
        let (_dir, index) = temp_index();
        index
            .add(&page(
                "https://example.com/p",
                "Title",
                "The quick brown fox jumps over the lazy dog.",
            ))
            .unwrap();
        index.commit().unwrap();
        let hits = index.search("quick fox", 5).unwrap();
        assert!(hits[0].snippet.starts_with("The quick brown fox"));
    }

    #[test]
    fn an_index_from_an_older_schema_is_reported_clearly() {
        let dir = TempDir::new().unwrap();
        let mut builder = Schema::builder();
        builder.add_text_field("url", STRING | STORED);
        Index::create_in_dir(dir.path(), builder.build()).unwrap();
        let error = LocalIndex::open(dir.path()).err().expect("must fail");
        assert!(error.contains("older version"), "{error}");
    }

    #[test]
    fn documents_record_when_they_were_indexed_and_can_be_listed() {
        let (_dir, index) = temp_index();
        index
            .add_at(
                &page("https://b.example/two", "Two", "second"),
                1_700_000_200,
                None,
            )
            .unwrap();
        index
            .add_at(
                &page("https://a.example/one", "One", "first"),
                1_700_000_100,
                None,
            )
            .unwrap();
        index.commit().unwrap();
        assert_eq!(
            index.indexed_at("https://a.example/one").unwrap(),
            Some(1_700_000_100)
        );
        assert_eq!(index.indexed_at("https://missing.example/").unwrap(), None);
        assert_eq!(
            index.urls().unwrap(),
            vec![
                "https://a.example/one".to_string(),
                "https://b.example/two".to_string()
            ]
        );

        // The normal write path stamps the document with the current time.
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        index
            .add(&page("https://c.example/now", "Now", "recent"))
            .unwrap();
        index.commit().unwrap();
        let stamped = index.indexed_at("https://c.example/now").unwrap().unwrap();
        assert!(stamped >= before, "{stamped} < {before}");
        assert_eq!(index.urls().unwrap().len(), 3);
    }

    #[test]
    fn opening_an_empty_or_corrupt_index_never_repairs_it_implicitly() {
        let dir = TempDir::new().unwrap();
        assert!(LocalIndex::open(dir.path()).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let metadata = dir.path().join("meta.json");
        std::fs::write(&metadata, "broken metadata").unwrap();
        assert!(LocalIndex::open(dir.path()).is_err());
        assert!(LocalIndex::open_for_write(dir.path()).is_err());
        assert_eq!(
            std::fs::read_to_string(metadata).unwrap(),
            "broken metadata"
        );
    }

    #[test]
    fn recrawls_replace_a_url_and_noindex_removes_it() {
        let (_dir, index) = temp_index();
        let url = "https://docs.example/page";
        index.add(&page(url, "Obsolete", "obsolete text")).unwrap();
        index.add(&page(url, "Current", "current text")).unwrap();
        index.commit().unwrap();
        assert_eq!(index.document_count(), 1);
        assert!(index.search("obsolete", 10).unwrap().is_empty());
        assert_eq!(index.search("current", 10).unwrap()[0].title, "Current");

        index.add(&page(url, "Updated", "updated text")).unwrap();
        index.commit().unwrap();
        assert_eq!(index.document_count(), 1);
        assert!(index.search("current", 10).unwrap().is_empty());
        assert!(index.has_url(url));
        index.remove(url).unwrap();
        index.commit().unwrap();
        assert!(!index.has_url(url));
        assert_eq!(index.document_count(), 0);
    }

    #[test]
    fn technical_punctuation_is_text_not_query_syntax() {
        let (_dir, index) = temp_index();
        index
            .add(&page(
                "https://docs.example/arc",
                "Shared ownership",
                "std::sync::Arc reference counting",
            ))
            .unwrap();
        index
            .add(&page(
                "https://docs.example/literal",
                "Syntax",
                "title:secret is a literal field selector",
            ))
            .unwrap();
        index
            .add(&page(
                "https://docs.example/other",
                "secret",
                "unrelated information",
            ))
            .unwrap();
        index.commit().unwrap();
        let hits = index.search("std::sync::Arc", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].url.ends_with("/arc"));
        let hits = index.search("title:secret", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].url.ends_with("/literal"));
        assert!(index.search("ownership", 0).unwrap().is_empty());
    }

    #[test]
    fn a_named_api_matches_both_translations_of_its_reference_in_a_long_question() {
        let (_dir, index) = temp_index();
        let en = "https://docs.example/en/Tree/findNode";
        let ja = "https://docs.example/ja/Tree/findNode";
        for candidate in [
            page(
                en,
                "Tree.findNode()",
                "Search by key. Returns null on failure.",
            ),
            page(ja, "Tree.findNode()", "キーで検索して失敗時は空値を返す。"),
            page(
                "https://other.example/findNode",
                "Generic tips",
                "Call findNode().",
            ),
            page("https://other.example/other", "Using findNode", "Details"),
        ] {
            index.add(&candidate).unwrap();
        }
        index.commit().unwrap();

        for query in [
            "findNode の key 検索と失敗時の戻り値",
            "What happens if findNode fails to locate a key?",
        ] {
            let hits = index.search(query, 5).unwrap();
            assert_eq!(hits.len(), 2, "{query} {hits:?}");
            for target in [en, ja] {
                assert!(hits.iter().any(|hit| hit.url == target));
            }
            assert!(
                index
                    .search_filtered(query, 5, &["other.example".into()], &[], false)
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(index.search("findNode missing", 5).unwrap().is_empty());
    }

    #[test]
    fn a_mixed_question_about_a_plain_symbol_needs_context_in_either_edition() {
        let pages = [
            page(
                "https://manual.example/en/network/device/scan",
                "Device: scan()",
                "Scan searches for a nearby connection.",
            ),
            page(
                "https://manual.example/ja/network/device/scan",
                "Device: scan()",
                "scan は近くの接続を探して機器を検出します。",
            ),
            page(
                "https://manual.example/en/device/scan",
                "Device: scan()",
                "Inspect an image.",
            ),
            page(
                "https://manual.example/en/network/other",
                "Device: scan()",
                "Inspect an image.",
            ),
        ];
        let hits =
            LocalIndex::rank_snapshot("scan の network で使える機器を検出する方法を調べる", &pages)
                .unwrap();
        assert_eq!(hits.len(), 2);
        assert!(
            hits.iter()
                .all(|hit| hit.url.ends_with("network/device/scan"))
        );
    }

    #[test]
    fn two_general_words_cannot_replace_the_topic_of_a_mixed_question() {
        let pages = [page(
            "https://manual.example/cargo/overview",
            "Cargo build",
            "A guide to dependency downloads.",
        )];
        for query in [
            "cargo build 木星 地質 探査",
            "cargo build JupiterOrbit 木星 地質 探査",
        ] {
            let hits = LocalIndex::rank_snapshot(query, &pages).unwrap();
            assert!(hits.is_empty(), "{query}: {hits:?}");
        }
        let hits = LocalIndex::rank_snapshot("cargo build", &pages).unwrap();
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn a_broad_category_needs_visible_context_to_admit_a_translation() {
        let mut pages = vec![
            page(
                "https://guide.example/nova/atlas",
                "Nova: Atlas",
                "星座を調べるための資料。",
            ),
            page(
                "https://guide.example/nova/about",
                "Nova",
                "A list of topics, including Atlas.",
            ),
        ];
        let urls: Vec<_> = (0..150)
            .map(|i| format!("https://guide.example/nova/{i}"))
            .collect();
        for url in &urls {
            pages.push(page(url, "Nova", "Documentation."));
        }
        let hits =
            LocalIndex::rank_snapshot("Nova の Atlas で星の名前を調べる方法を知りたい", &pages)
                .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, pages[0].url);
    }

    #[test]
    fn mixed_language_queries_require_both_topics() {
        let (_dir, index) = temp_index();
        for (url, title, body) in [
            (
                "https://docs.example/rust",
                "Rust のメモリ管理",
                "所有権と借用",
            ),
            (
                "https://docs.example/ram",
                "メモリ メモリ メモリ",
                "ハードウェアの仕様",
            ),
            (
                "https://docs.example/python",
                "Python のメモリ管理",
                "オブジェクトの寿命",
            ),
        ] {
            index.add(&page(url, title, body)).unwrap();
        }
        index.commit().unwrap();
        let hits = index.search("Rust メモリ管理", 10).unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].url.ends_with("/rust"));
    }

    #[test]
    fn japanese_variants_rerank_only_matching_pages() {
        let (_dir, index) = temp_index();
        let intro = "入門者向けの解説";
        for (url, title, body) in [
            ("https://docs.example/", "Rust の所有権リファレンス", intro),
            (
                "https://guide.example/",
                "Rust の所有権チュートリアル",
                intro,
            ),
            ("https://other.example/", "Linux チュートリアル", ""),
        ] {
            index.add(&page(url, title, body)).unwrap();
        }
        index.commit().unwrap();
        let search = |query| index.search(query, 5).unwrap();
        let hits = search("Rust 入門 所有権");
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert_eq!(hits[0].title, "Rust の所有権チュートリアル", "{hits:?}");
        assert!(search("Linux 入門").is_empty());
        let filtered = index
            .search_filtered("Rust 入門 所有権", 5, &[], &["guide.example".into()], false)
            .unwrap();
        assert_eq!(filtered, hits[1..]);

        let single = search("入門");
        assert_eq!(single.len(), 2);
        assert_eq!(single[0].score, single[1].score);
        for query in [
            "Rust 所有権",
            r#"Rust "入門" 所有権"#,
            "Rust -入門 所有権",
            "Rust NOT 入門 所有権",
            "Rust title:入門 所有権",
        ] {
            assert_eq!(
                search(query)[0].title,
                "Rust の所有権リファレンス",
                "{query}"
            );
        }
        assert_eq!(
            search("Rust 入門 チュートリアル"),
            search(r#"Rust 入門 "チュートリアル""#)
        );
    }

    #[test]
    fn japanese_variants_reward_the_long_vowel_spelling() {
        let (_dir, index) = temp_index();
        index
            .add(&page(
                "https://docs.example/lua",
                "Lua インタープリタの使い方",
                "",
            ))
            .unwrap();
        index.commit().unwrap();
        let plain = index.search("Lua インタプリタの使い方", 5).unwrap();
        let quoted = index.search(r#"Lua "インタプリタ"の使い方"#, 5).unwrap();
        assert!(plain[0].score > quoted[0].score);
    }

    #[test]
    fn mixed_scripts_without_spaces_still_match_existing_indexes() {
        let (_dir, index) = temp_index();
        index
            .add(&page(
                "https://docs.example/rust",
                "Rustの所有権",
                "借用の規則",
            ))
            .unwrap();
        index.commit().unwrap();
        assert_eq!(index.search("Rustの所有権", 10).unwrap().len(), 1);
        assert_eq!(index.search("Rust 所有権", 10).unwrap().len(), 1);
        assert!(index.search("Python 所有権", 10).unwrap().is_empty());
        assert!(
            index
                .search_range("規則", 10_000..10_001, &[], &[], false)
                .is_err()
        );
        assert!(index.search(&"語".repeat(257), 10).is_err());
        assert!(
            index
                .search_filtered("Rust", 10, &vec!["example.org".into(); 65], &[], false)
                .is_err()
        );
    }

    #[test]
    fn cjk_matches_need_more_than_one_shared_bigram() {
        let (_dir, index) = temp_index();
        index
            .add(&page(
                "https://docs.example/forecast",
                "東京の気象予報",
                "降水確率の解説",
            ))
            .unwrap();
        index
            .add(&page(
                "https://docs.example/map",
                "東京 東京 東京",
                "鉄道路線と地図",
            ))
            .unwrap();
        index
            .add(&page(
                "https://docs.example/news",
                "気象情報",
                "大阪のニュース",
            ))
            .unwrap();
        index.commit().unwrap();
        let hits = index.search("東京 気象予報", 10).unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].url.ends_with("/forecast"));
    }

    #[test]
    fn phrase_boost_uses_positions_without_url_field_errors() {
        let (_dir, index) = temp_index();
        index
            .add(&page(
                "https://a.example/scattered",
                "Notes",
                "alpha filler beta",
            ))
            .unwrap();
        index
            .add(&page(
                "https://b.example/phrase",
                "Notes",
                "alpha beta filler",
            ))
            .unwrap();
        index.commit().unwrap();
        let hits = index.search("alpha beta", 10).unwrap();
        assert!(hits[0].url.ends_with("/phrase"), "{hits:?}");
        assert!(hits[0].score > hits[1].score);
    }

    #[test]
    fn host_filters_are_applied_before_top_k() {
        let (_dir, index) = temp_index();
        for n in 0..25 {
            index
                .add(&page(
                    &format!("https://noise.example/{n}"),
                    "Actor mailbox",
                    "actor mailbox",
                ))
                .unwrap();
        }
        let target = "https://docs.target.example/guide";
        index
            .add(&page(
                target,
                "Guide",
                "an actor uses a mailbox to receive messages",
            ))
            .unwrap();
        index
            .add(&page(
                "https://target.example.evil.test/guide",
                "Actor mailbox",
                "actor mailbox",
            ))
            .unwrap();
        index.commit().unwrap();
        assert!(
            !index
                .search("actor mailbox", 20)
                .unwrap()
                .iter()
                .any(|hit| hit.url == target)
        );
        let hits = index
            .search_filtered(
                "actor mailbox",
                1,
                &["https://www.target.example/".into()],
                &[],
                false,
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, target);
        assert!(
            index
                .search_filtered(
                    "actor mailbox",
                    10,
                    &["target.example".into()],
                    &["docs.target.example".into()],
                    false,
                )
                .unwrap()
                .is_empty()
        );
        assert!(
            index
                .search_filtered("actor mailbox", 10, &["".into()], &[], false)
                .unwrap()
                .is_empty()
        );
        let first = index
            .search_filtered("actor mailbox", 5, &[], &[], false)
            .unwrap();
        let next = index
            .search_range("actor mailbox", 5..10, &[], &[], false)
            .unwrap();
        assert_eq!(next.len(), 5);
        assert!(
            next.iter()
                .all(|hit| !first.iter().any(|previous| previous.url == hit.url))
        );
    }
}
