//! In-memory asynchronous job store for crawls and batch scrapes.

use crate::crawl::scope::Scope;
use crate::crawl::{
    CrawlError, CrawlEvent, CrawlOptions, CrawlResult, CrawlStop, crawl, prepare_seed,
};
use crate::engine::Engine;
use crate::error::Result;
use crate::model::{Document, ScrapeOptions};
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::task::AbortHandle;

pub const DEFAULT_JOB_TTL: Duration = Duration::from_secs(3600);
pub const DEFAULT_BATCH_CONCURRENCY: usize = 16;
pub const MAX_BATCH_CONCURRENCY: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Crawl,
    Batch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Scraping,
    Completed,
    /// A crawl the site blocked (429, an AWS WAF challenge, or repeated
    /// 403s).
    Stopped,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            JobStatus::Scraping => "scraping",
            JobStatus::Completed => "completed",
            JobStatus::Stopped => "stopped",
            JobStatus::Failed => "failed",
            JobStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug)]
struct Job {
    kind: JobKind,
    status: JobStatus,
    total: usize,
    data: Vec<Document>,
    errors: Vec<CrawlError>,
    robots_blocked: Vec<String>,
    truncated: bool,
    not_fetched: usize,
    stopped: Option<CrawlStop>,
    failure: Option<String>,
    created: Instant,
    task: Option<AbortHandle>,
}

/// Thread-safe job map; every create and lookup prunes expired jobs.
#[derive(Debug)]
pub struct JobStore {
    jobs: Mutex<HashMap<String, Job>>,
    ttl: Duration,
}

impl JobStore {
    pub fn new(ttl: Duration) -> Arc<JobStore> {
        Arc::new(JobStore {
            jobs: Mutex::new(HashMap::new()),
            ttl,
        })
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Job>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn prune(&self, jobs: &mut HashMap<String, Job>) {
        let ttl = self.ttl;
        jobs.retain(|_, job| {
            let alive = job.created.elapsed() < ttl;
            if !alive && let Some(t) = &job.task {
                t.abort();
            }
            alive
        });
    }

    /// Creates a job in `scraping` state and returns its UUID.
    pub fn create(&self, kind: JobKind, total: usize) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let mut jobs = self.lock();
        self.prune(&mut jobs);
        jobs.insert(
            id.clone(),
            Job {
                kind,
                status: JobStatus::Scraping,
                total,
                data: Vec::new(),
                errors: Vec::new(),
                robots_blocked: Vec::new(),
                truncated: false,
                not_fetched: 0,
                stopped: None,
                failure: None,
                created: Instant::now(),
                task: None,
            },
        );
        id
    }

    fn with_job(&self, id: &str, f: impl FnOnce(&mut Job)) {
        if let Some(job) = self.lock().get_mut(id) {
            f(job);
        }
    }

    fn attach_task(&self, id: &str, handle: AbortHandle) {
        let mut jobs = self.lock();
        match jobs.get_mut(id) {
            Some(job) if job.status == JobStatus::Scraping => job.task = Some(handle),
            Some(_) => {}
            None => handle.abort(),
        }
    }

    /// Status JSON of a job, or `None` if unknown/expired/of another kind.
    pub fn status(&self, id: &str, kind: JobKind) -> Option<Value> {
        let mut jobs = self.lock();
        self.prune(&mut jobs);
        let job = jobs.get(id).filter(|j| j.kind == kind)?;
        let remaining = self.ttl.saturating_sub(job.created.elapsed());
        let mut v = json!({
            "success": true,
            "status": job.status.as_str(),
            "total": job.total.max(job.data.len()),
            "completed": job.data.len(),
            "creditsUsed": 0,
            "expiresInSeconds": remaining.as_secs(),
            "errors": job.errors,
            "data": job.data,
        });
        if kind == JobKind::Crawl {
            v["robotsBlocked"] = json!(job.robots_blocked);
            v["truncated"] = json!(job.truncated);
            v["notFetched"] = json!(job.not_fetched);
            v["stopped"] = json!(job.stopped);
        }
        if let Some(f) = &job.failure {
            v["error"] = json!(f);
        }
        Some(v)
    }

    /// Cancels a job (aborting its task if still running). Returns the
    /// resulting status, or `None` if unknown/expired.
    pub fn cancel(&self, id: &str, kind: JobKind) -> Option<JobStatus> {
        let mut jobs = self.lock();
        self.prune(&mut jobs);
        let job = jobs.get_mut(id).filter(|j| j.kind == kind)?;
        if job.status == JobStatus::Scraping {
            if let Some(t) = job.task.take() {
                t.abort();
            }
            job.status = JobStatus::Cancelled;
        }
        Some(job.status)
    }

    /// Aborts every running job (graceful shutdown).
    pub fn cancel_all(&self) {
        for job in self.lock().values_mut() {
            if job.status == JobStatus::Scraping {
                if let Some(t) = job.task.take() {
                    t.abort();
                }
                job.status = JobStatus::Cancelled;
            }
        }
    }

    fn finish_crawl(&self, id: &str, result: Result<CrawlResult>) {
        match result {
            Ok(r) => {
                self.with_job(id, |job| {
                    job.truncated = r.truncated;
                    job.not_fetched = r.not_fetched;
                });
                self.finish(id, None);
            }
            Err(e) => self.finish(id, Some(e.message)),
        }
    }

    fn finish(&self, id: &str, failure: Option<String>) {
        self.with_job(id, |job| {
            if job.status == JobStatus::Scraping {
                job.status = if failure.is_some() {
                    JobStatus::Failed
                } else if job.stopped.is_some() {
                    JobStatus::Stopped
                } else {
                    JobStatus::Completed
                };
                job.failure = failure;
                job.task = None;
            }
        });
    }
}

/// Validates a crawl request synchronously (URL, policy, regexes) so callers
/// get immediate errors, then runs it as a background job.
pub fn start_crawl(
    engine: &Engine,
    store: &Arc<JobStore>,
    url: &str,
    opts: CrawlOptions,
) -> Result<String> {
    let seed = prepare_seed(engine, url)?;
    Scope::new(&seed, &opts.scope)?;
    let id = store.create(JobKind::Crawl, 1);
    let engine = engine.clone();
    let task_store = store.clone();
    let task_id = id.clone();
    let seed = seed.to_string();
    let handle = tokio::spawn(async move {
        let s = task_store.clone();
        let jid = task_id.clone();
        let result = crawl(&engine, &seed, &opts, move |ev| {
            s.with_job(&jid, |job| {
                if job.status != JobStatus::Scraping {
                    return;
                }
                match ev {
                    CrawlEvent::Page(doc) => job.data.push(doc.clone()),
                    CrawlEvent::Error(e) => job.errors.push(e.clone()),
                    CrawlEvent::RobotsBlocked(u) => job.robots_blocked.push(u.to_string()),
                    CrawlEvent::Stopped(stop) => job.stopped = Some(stop.clone()),
                    CrawlEvent::Total(t) => job.total = t,
                }
            });
        })
        .await;
        task_store.finish_crawl(&task_id, result);
    });
    store.attach_task(&id, handle.abort_handle());
    Ok(id)
}

/// Starts a batch scrape job; per-URL failures are recorded in `errors`.
pub fn start_batch(
    engine: &Engine,
    store: &Arc<JobStore>,
    urls: Vec<String>,
    opts: ScrapeOptions,
    concurrency: usize,
) -> String {
    let id = store.create(JobKind::Batch, urls.len());
    let engine = engine.clone();
    let task_store = store.clone();
    let task_id = id.clone();
    let concurrency = concurrency.clamp(1, MAX_BATCH_CONCURRENCY);
    let handle = tokio::spawn(async move {
        let opts = Arc::new(opts);
        let mut results = futures::stream::iter(urls.into_iter().map(|u| {
            let engine = engine.clone();
            let opts = opts.clone();
            async move {
                let r = engine.scrape(&u, &opts).await;
                (u, r)
            }
        }))
        .buffer_unordered(concurrency);
        while let Some((url, r)) = results.next().await {
            task_store.with_job(&task_id, |job| {
                if job.status != JobStatus::Scraping {
                    return;
                }
                match r {
                    Ok(doc) => job.data.push(doc),
                    Err(e) => job.errors.push(CrawlError::new(&url, &e)),
                }
            });
        }
        task_store.finish(&task_id, None);
    });
    store.attach_task(&id, handle.abort_handle());
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_and_kinds() {
        let store = JobStore::new(DEFAULT_JOB_TTL);
        let id = store.create(JobKind::Crawl, 3);
        let s = store.status(&id, JobKind::Crawl).unwrap();
        assert_eq!(s["status"], "scraping");
        assert_eq!(s["total"], 3);
        assert_eq!(s["completed"], 0);
        assert!(s["expiresInSeconds"].as_u64().unwrap() > 3500);
        assert!(store.status(&id, JobKind::Batch).is_none());
        assert_eq!(
            store.cancel(&id, JobKind::Crawl),
            Some(JobStatus::Cancelled)
        );
        store.finish(&id, None);
        assert_eq!(
            store.status(&id, JobKind::Crawl).unwrap()["status"],
            "cancelled"
        );
        assert!(store.status("nope", JobKind::Crawl).is_none());
        assert!(store.cancel("nope", JobKind::Crawl).is_none());
    }

    #[test]
    fn expired_jobs_are_pruned() {
        let store = JobStore::new(Duration::from_millis(1_000));
        let id = store.create(JobKind::Batch, 1);
        assert!(store.status(&id, JobKind::Batch).is_some());
        std::thread::sleep(Duration::from_millis(1_300));
        assert!(store.status(&id, JobKind::Batch).is_none());
        assert!(store.cancel(&id, JobKind::Batch).is_none());
    }

    #[test]
    fn failure_is_reported() {
        let store = JobStore::new(DEFAULT_JOB_TTL);
        let id = store.create(JobKind::Crawl, 1);
        store.finish(&id, Some("boom".into()));
        let s = store.status(&id, JobKind::Crawl).unwrap();
        assert_eq!(s["status"], "failed");
        assert_eq!(s["error"], "boom");
    }
}
