//! The transfer engine (milestone 14d, `FT:11-346`, `CFT:81-195`, `CD:447-450`): one app-wide
//! set of download jobs that turns each conductor reply into `Action`s and never touches the
//! disk or the wire itself. Pure. Everything a reply holds is hostile: sizes are never used to
//! allocate, every buffer is bounded by the chunk size times the window, and a reply for a
//! finished job is ignored.

use crate::layout::PaneId;
use crate::remote_file::{decode_fetch, RemoteFile};
use crate::ssh_files::{check, Chunk, FileError, FileSub, RemoteZipReply, GARBAGE};
use std::collections::{HashMap, HashSet, VecDeque};

/// Free space a download never uses: before each write of a stream with no claimed size the
/// drive must keep this much free after it.
pub const RESERVE: u64 = 1 << 30;

/// Whether `add` more bytes fit on a drive with `free` bytes free and still leave `RESERVE`.
pub fn has_room(free: u64, add: u64) -> bool {
    free.checked_sub(RESERVE).is_some_and(|f| f >= add)
}

/// A single-stream fetch asks this many bytes (`b1df11bf0`).
pub const STREAM_CHUNK: u64 = CHUNK;
/// A chunked fetch asks this many (`FT:130-306`).
pub const CHUNK: u64 = 4096;
/// Fetches a download keeps in flight.
pub const MAX_IN_FLIGHT: usize = 8;
/// Chunked downloads running at once (`CD:447-450`).
pub const MAX_DOWNLOADS: usize = 2;
/// An upload appends this many bytes per command (`120de33b4`).
pub const UPLOAD_CHUNK: usize = 16 * 1024;
/// Names an upload tries for a free one: `f`, `f (2)` ... `f (100)` (`FT:348-418`).
pub const NAME_TRIES: usize = 100;
/// Total stat probes an upload may run across retries when concurrent releases occur (`690032eb8`).
pub const MAX_NAME_ATTEMPTS: usize = NAME_TRIES * 10;
/// `FT:348-418`.
pub const TOO_MANY: &str = "Too many iterations to find a valid file name on remote host for upload";

/// Error shown when checking whether an upload destination already exists fails (`5c3a2150d`).
pub fn name_check_failed(path: &str, reason: &str) -> String {
    let filename = path.trim_end_matches('/').rsplit('/').next().unwrap_or(path);
    let shown = crate::inert_files::shown_name(filename);
    format!("Couldn\u{2019}t check whether \u{201c}{shown}\u{201d} already exists on the remote host, so it was not uploaded: {reason}")
}

/// The hidden name a file is uploaded under before it moves into place.
pub fn upload_temp(dest: &str, uuid: &str) -> String {
    format!("{dest}.uploading-{uuid}")
}

pub type JobId = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    File,
    Directory,
    ZipOfFolder,
    Uploaded { remote_name: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Send { job: JobId, tag: u64, pane: PaneId, sub: FileSub, high: bool },
    Fire { pane: PaneId, sub: FileSub },
    Size { job: JobId, size: Option<u64> },
    Write { job: JobId, bytes: Vec<u8> },
    Sent { job: JobId, bytes: u64 },
    Note { job: JobId, note: String },
    Unzip { job: JobId },
    Done { job: JobId, result: Result<Outcome, String> },
}

/// `FT:200-206` (`Download ended prematurely`).
pub fn premature(received: u64, size: u64) -> String {
    format!("Download ended prematurely (received {received} of {size} bytes)")
}

/// `FT:140-142`.
pub fn not_regular(path: &str, host: &str) -> String {
    format!("{path} on {host} is not a regular file")
}

/// The longest remote zip path taken (the remote chose it; it only goes back to the remote).
const ZIP_PATH_MAX: usize = 4096;

/// What a job does once it holds its slot.
#[derive(Clone, Copy, Debug)]
enum Ready {
    Zip,
    File(u64),
}

/// A chunked file's window (`DownloadState`, `FT:180-206`). Everything here is bounded by
/// `MAX_IN_FLIGHT` chunks of `CHUNK` bytes; the claimed size only bounds how many fetches are issued.
struct Chunks {
    size: u64,
    next: u64,
    pending: VecDeque<u64>,
    arrived: HashMap<u64, Vec<u8>>,
    received: u64,
    exhausted: bool,
}

/// Pipelined single-stream download window (`b1df11bf0`): up to `MAX_IN_FLIGHT` 4 KiB requests
/// in flight, writing in offset order, continuing past `size` if the file grew.
struct StreamChunks {
    size: Option<u64>,
    next: u64,
    pending: VecDeque<u64>,
    arrived: HashMap<u64, Vec<u8>>,
    received: u64,
    exhausted: bool,
}

impl StreamChunks {
    fn may_request_more(&self) -> bool {
        if self.exhausted {
            return false;
        }
        match self.size {
            None => true,
            Some(expected) => self.next <= expected.max(self.received),
        }
    }
}

/// What a step leaves its job as.
enum Flow {
    Keep,
    End(Result<Outcome, String>),
}

fn fail(e: impl ToString) -> Flow {
    Flow::End(Err(e.to_string()))
}

enum State {
    Stat,
    Zip,
    ZipStat,
    Waiting(Ready),
    Stream(StreamChunks),
    Chunks(Chunks),
    Unzipping,
    /// An upload's `create` is out.
    UpCreate,
    /// An upload's `append` of the chunk at `offset` is out.
    UpAppend { offset: usize },
    /// An upload's name probe: the stat of try `n` (0 based) is out.
    UpProbe { n: usize, releases_before: u64, attempts: usize },
    /// An upload's `mv` onto `name` is out.
    UpMove { name: String },
}

/// What an upload keeps (the data is read whole; the caller caps it, P19).
struct Upload {
    temp: String,
    data: Vec<u8>,
}

struct Job {
    pane: PaneId,
    path: String,
    host: String,
    chunked: bool,
    /// A page's job (the ssh page, 13x8): it ends at the first stat unless the path is a regular file,
    /// so a folder is never zipped on the remote for a page.
    file_only: bool,
    /// The remote zip of a folder, once it exists: removed when the job ends, success or not.
    zip: Option<String>,
    /// What is fetched now: the path, or the zip.
    fetch_path: String,
    holds_slot: bool,
    state: State,
    up: Option<Upload>,
    /// Reserved remote destination path held by an upload until `mv` finishes or the job ends.
    reserved_name: Option<String>,
}

pub struct Transfers {
    jobs: HashMap<JobId, Job>,
    /// Request tag to the job waiting for it.
    tags: HashMap<u64, JobId>,
    next_job: JobId,
    next_tag: u64,
    running: usize,
    /// Chunked jobs that have their file or folder but no slot yet, in arrival order.
    queue: VecDeque<JobId>,
    /// Remote names currently claimed by in-flight uploads per pane (`690032eb8`).
    upload_reserved: HashMap<PaneId, HashSet<String>>,
    /// Release generation per pane so concurrent uploads re-check stale existence results.
    upload_releases: HashMap<PaneId, u64>,
}

impl Default for Transfers {
    fn default() -> Self {
        Transfers::new()
    }
}

impl Transfers {
    pub fn new() -> Transfers {
        Transfers {
            jobs: HashMap::new(),
            tags: HashMap::new(),
            next_job: 1,
            next_tag: 1,
            running: 0,
            queue: VecDeque::new(),
            upload_reserved: HashMap::new(),
            upload_releases: HashMap::new(),
        }
    }

    /// Win-click: one stream, no slot (`CFT:81-99`).
    pub fn download(&mut self, pane: PaneId, remote: &str) -> (JobId, Vec<Action>) {
        self.add(pane, remote, "", false)
    }

    /// Download Files: chunked, two at a time (`FT:130-306`).
    pub fn download_chunked(&mut self, pane: PaneId, remote: &str, host: &str) -> (JobId, Vec<Action>) {
        self.add(pane, remote, host, true)
    }

    /// A page's stream (13x8, the ssh page): `download`, but the job ends at the first stat with
    /// `ssh_page::NOT_A_FILE` when the path is a folder or not a regular file, before any `Zip` is sent.
    pub fn download_file_only(&mut self, pane: PaneId, remote: &str) -> (JobId, Vec<Action>) {
        let (id, out) = self.add(pane, remote, "", false);
        if let Some(j) = self.jobs.get_mut(&id) {
            j.file_only = true;
        }
        (id, out)
    }

    fn add(&mut self, pane: PaneId, remote: &str, host: &str, chunked: bool) -> (JobId, Vec<Action>) {
        let id = self.next_job;
        self.next_job += 1;
        let job = Job { pane, path: remote.to_string(), host: host.to_string(), chunked, file_only: false, zip: None, fetch_path: remote.to_string(), holds_slot: false, state: State::Stat, up: None, reserved_name: None };
        let mut out = Vec::new();
        self.send(id, &job, FileSub::Stat { path: remote.to_string() }, &mut out);
        self.jobs.insert(id, job);
        (id, out)
    }

    /// Alt-drop: `data` goes to `dest` over the conductor (`FT:348-418`, `120de33b4`): a hidden
    /// temp is created, appended in `UPLOAD_CHUNK` (16 KiB) chunks, a free name is probed with
    /// `stat`, and the temp moves there. Any failure removes the temp. No slot: uploads are not queued.
    pub fn upload(&mut self, pane: PaneId, dest: &str, data: Vec<u8>, uuid: &str) -> (JobId, Vec<Action>) {
        let id = self.next_job;
        self.next_job += 1;
        let temp = upload_temp(dest, uuid);
        let job = Job { pane, path: dest.to_string(), host: String::new(), chunked: true, file_only: false, zip: None, fetch_path: dest.to_string(), holds_slot: false, state: State::UpCreate, up: Some(Upload { temp: temp.clone(), data }), reserved_name: None };
        let mut out = Vec::new();
        self.send(id, &job, FileSub::Create { path: temp, content: Vec::new() }, &mut out);
        self.jobs.insert(id, job);
        (id, out)
    }

    pub fn running(&self) -> usize {
        self.running
    }

    /// The local side could not go on (no room, a write or the mark failed): the job ends with
    /// `reason`, its slot is freed and its remote zip removed, and the queue moves on. Replies
    /// for it that are still on the way are ignored. A job that is not live gives `[]`.
    pub fn fail(&mut self, job: JobId, reason: &str) -> Vec<Action> {
        let Some(j) = self.jobs.remove(&job) else { return Vec::new() };
        let mut out = Vec::new();
        self.end(job, j, Err(reason.to_string()), &mut out);
        self.pump(&mut out);
        out
    }

    pub fn is_live(&self, job: JobId) -> bool {
        self.jobs.contains_key(&job)
    }

    /// Keeps the job or ends it, as `flow` says.
    fn settle(&mut self, id: JobId, j: Job, flow: Flow, out: &mut Vec<Action>) {
        match flow {
            Flow::Keep => {
                self.jobs.insert(id, j);
            }
            Flow::End(result) => self.end(id, j, result, out),
        }
    }

    fn send(&mut self, id: JobId, job: &Job, sub: FileSub, out: &mut Vec<Action>) {
        let tag = self.next_tag;
        self.next_tag += 1;
        self.tags.insert(tag, id);
        out.push(Action::Send { job: id, tag, pane: job.pane, sub, high: false });
    }

    /// A reply to the request `tag` of `job`. A reply for a finished job or an unknown tag is `[]`.
    pub fn reply(&mut self, job: JobId, tag: u64, content: &str, status: i32) -> Vec<Action> {
        if self.tags.get(&tag) != Some(&job) {
            return Vec::new();
        }
        self.tags.remove(&tag);
        let Some(mut j) = self.jobs.remove(&job) else { return Vec::new() };
        let mut out = Vec::new();
        let flow = self.step(job, &mut j, tag, content, status, &mut out);
        self.settle(job, j, flow, &mut out);
        self.pump(&mut out);
        out
    }

    /// The local unzip finished (`FT:150-172`).
    pub fn unzipped(&mut self, job: JobId, result: Result<(), String>) -> Vec<Action> {
        if !matches!(self.jobs.get(&job).map(|j| &j.state), Some(State::Unzipping)) {
            return Vec::new();
        }
        let j = self.jobs.remove(&job).unwrap();
        let mut out = Vec::new();
        match result {
            Ok(()) => self.end(job, j, Ok(Outcome::Directory), &mut out),
            Err(e) => self.end(job, j, Err(e), &mut out),
        }
        self.pump(&mut out);
        out
    }

    /// Ends a job: its remote zip is removed, its tags forgotten, its slot freed. The caller pumps.
    fn end(&mut self, id: JobId, j: Job, result: Result<Outcome, String>, out: &mut Vec<Action>) {
        // A failed upload removes its hidden temp (a finished one has moved it).
        let leftover = j.up.as_ref().filter(|_| result.is_err()).map(|u| u.temp.clone());
        let fire = j.zip.or(leftover).map(|z| Action::Fire { pane: j.pane, sub: FileSub::Rm { path: z, recursive: false } });
        let done = Action::Done { job: id, result };
        // A chunked download removes the zip before it reports (`FT:150-172`), a stream after (`FT:338-342`).
        if j.chunked {
            out.extend(fire);
            out.push(done);
        } else {
            out.push(done);
            out.extend(fire);
        }
        if let Some(name) = j.reserved_name {
            if let Some(set) = self.upload_reserved.get_mut(&j.pane) {
                set.remove(&name);
                if set.is_empty() {
                    self.upload_reserved.remove(&j.pane);
                }
            }
            *self.upload_releases.entry(j.pane).or_insert(0) += 1;
        }
        self.tags.retain(|_, v| *v != id);
        if j.holds_slot {
            self.running -= 1;
        }
    }

    /// Starts waiting jobs while slots are free, in arrival order.
    fn pump(&mut self, out: &mut Vec<Action>) {
        while self.running < MAX_DOWNLOADS {
            let Some(id) = self.queue.pop_front() else { break };
            let Some(mut j) = self.jobs.remove(&id) else { continue };
            let State::Waiting(ready) = j.state else {
                self.jobs.insert(id, j);
                continue;
            };
            self.running += 1;
            j.holds_slot = true;
            let flow = self.begin(id, &mut j, ready, out);
            self.settle(id, j, flow, out);
        }
    }

    /// A chunked job that has its slot starts its zip or its chunks.
    fn begin(&mut self, id: JobId, j: &mut Job, ready: Ready, out: &mut Vec<Action>) -> Flow {
        match ready {
            Ready::Zip => {
                j.state = State::Zip;
                let path = j.path.clone();
                self.send(id, j, FileSub::Zip { path }, out);
                Flow::Keep
            }
            Ready::File(size) => self.start_chunks(id, j, size, out),
        }
    }

    fn start_chunks(&mut self, id: JobId, j: &mut Job, size: u64, out: &mut Vec<Action>) -> Flow {
        out.push(Action::Size { job: id, size: Some(size) });
        let mut c = Chunks { size, next: 0, pending: VecDeque::new(), arrived: HashMap::new(), received: 0, exhausted: false };
        self.issue(id, j, &mut c, out);
        self.after_chunks(id, j, c, out)
    }

    /// Keeps the window, or finishes when nothing is pending: a file is done, a zip is
    /// unzipped by the local side (`Unzip`, then `unzipped`).
    fn after_chunks(&mut self, id: JobId, j: &mut Job, c: Chunks, out: &mut Vec<Action>) -> Flow {
        if !c.pending.is_empty() {
            j.state = State::Chunks(c);
            return Flow::Keep;
        }
        if j.zip.is_some() {
            j.state = State::Unzipping;
            out.push(Action::Unzip { job: id });
            Flow::Keep
        } else {
            Flow::End(Ok(Outcome::File))
        }
    }

    /// Issues fetches while fewer than eight are pending and the next offset is below the
    /// claimed size. The claim only bounds the count of fetches; nothing is sized by it.
    fn issue(&mut self, id: JobId, j: &Job, c: &mut Chunks, out: &mut Vec<Action>) {
        while !c.exhausted && c.pending.len() < MAX_IN_FLIGHT && c.next < c.size {
            let tag = self.next_tag;
            let sub = FileSub::Fetch { path: j.fetch_path.clone(), chunk: Some(Chunk { offset: c.next, size: CHUNK }), unique_id: Some(format!("{id}-{tag}")) };
            self.send(id, j, sub, out);
            c.pending.push_back(tag);
            match c.next.checked_add(CHUNK) {
                Some(n) => c.next = n,
                None => c.exhausted = true,
            }
        }
    }

    /// Runs the step for `tag`'s reply on the job's state.
    fn step(&mut self, id: JobId, j: &mut Job, tag: u64, content: &str, status: i32, out: &mut Vec<Action>) -> Flow {
        if j.up.is_some() {
            return self.step_upload(id, j, status, out);
        }
        if let Err(e) = check(status) {
            let msg = if matches!(j.state, State::Zip) { e.text() } else { e.transfer_failure_reason(true) };
            return fail(msg);
        }
        match std::mem::replace(&mut j.state, State::Stat) {
            State::Stat => self.on_stat(id, j, content, out),
            State::Zip => {
                let reply = RemoteZipReply::parse(content);
                if reply.path.is_empty() || reply.path.len() > ZIP_PATH_MAX {
                    return fail(GARBAGE);
                }
                if let Some(note) = reply.skipped_items_note() {
                    out.push(Action::Note { job: id, note });
                }
                j.zip = Some(reply.path.clone());
                j.fetch_path = reply.path.clone();
                j.state = State::ZipStat;
                self.send(id, j, FileSub::Stat { path: reply.path }, out);
                Flow::Keep
            }
            State::ZipStat => self.on_zip_stat(id, j, content, out),
            State::Stream(c) => self.on_stream(id, j, c, tag, content, out),
            State::Chunks(c) => self.on_chunk(id, j, c, tag, content, out),
            // Waiting and unzipping have no request out, so no reply can reach them.
            other => {
                j.state = other;
                Flow::Keep
            }
        }
    }

    /// An upload's reply (`FT:348-418`, `690032eb8`, `5c3a2150d`). Only a definite ENOENT
    /// (status 2) counts as free; any other stat error fails closed before moving.
    fn step_upload(&mut self, id: JobId, j: &mut Job, status: i32, out: &mut Vec<Action>) -> Flow {
        let state = std::mem::replace(&mut j.state, State::Stat);
        if let State::UpProbe { n, releases_before, attempts } = state {
            let proposed = Self::upload_name(&j.path, n);
            match check(status) {
                Ok(()) => {
                    return self.probe(id, j, n + 1, attempts, out);
                }
                Err(FileError::NotFound) => {
                    let cur_releases = self.upload_releases.get(&j.pane).copied().unwrap_or(0);
                    if cur_releases != releases_before {
                        return self.probe(id, j, n, attempts, out);
                    }
                    if self.upload_reserved.get(&j.pane).is_some_and(|s| s.contains(&proposed)) {
                        return self.probe(id, j, n + 1, attempts, out);
                    }
                    self.upload_reserved.entry(j.pane).or_default().insert(proposed.clone());
                    j.reserved_name = Some(proposed.clone());
                    let temp = j.up.as_ref().map(|u| u.temp.clone()).unwrap_or_default();
                    j.state = State::UpMove { name: proposed.clone() };
                    self.send(id, j, FileSub::Mv { source: temp, dest: proposed }, out);
                    return Flow::Keep;
                }
                Err(e) => {
                    return fail(name_check_failed(&j.path, e.text()));
                }
            }
        }
        if let Err(e) = check(status) {
            return fail(e.transfer_failure_reason(false));
        }
        match state {
            State::UpCreate => self.upload_next(id, j, 0, out),
            State::UpAppend { offset } => {
                let len = j.up.as_ref().map_or(0, |u| UPLOAD_CHUNK.min(u.data.len() - offset));
                out.push(Action::Sent { job: id, bytes: len as u64 });
                self.upload_next(id, j, offset + len, out)
            }
            State::UpMove { name } => {
                if let Some(u) = j.up.as_mut() {
                    u.temp.clear();
                }
                Flow::End(Ok(Outcome::Uploaded { remote_name: name }))
            }
            other => {
                j.state = other;
                Flow::Keep
            }
        }
    }

    /// The next chunk at `offset`, or the name probe when the data is all sent.
    fn upload_next(&mut self, id: JobId, j: &mut Job, offset: usize, out: &mut Vec<Action>) -> Flow {
        let Some(u) = j.up.as_ref() else { return fail(FileError::Internal.text()) };
        if offset >= u.data.len() {
            return self.probe(id, j, 0, 0, out);
        }
        let end = (offset + UPLOAD_CHUNK).min(u.data.len());
        let sub = FileSub::Append { path: u.temp.clone(), content: u.data[offset..end].to_vec() };
        j.state = State::UpAppend { offset };
        self.send(id, j, sub, out);
        Flow::Keep
    }

    /// `dest`, then `dest (2)` ... (`FT:348-418`).
    fn upload_name(dest: &str, n: usize) -> String {
        if n == 0 { dest.to_string() } else { format!("{dest} ({})", n + 1) }
    }

    fn probe(&mut self, id: JobId, j: &mut Job, mut n: usize, mut attempts: usize, out: &mut Vec<Action>) -> Flow {
        loop {
            if n >= NAME_TRIES || attempts >= MAX_NAME_ATTEMPTS {
                return fail(TOO_MANY);
            }
            attempts += 1;
            let path = Self::upload_name(&j.path, n);
            if self.upload_reserved.get(&j.pane).is_some_and(|s| s.contains(&path)) {
                n += 1;
                continue;
            }
            let releases_before = self.upload_releases.get(&j.pane).copied().unwrap_or(0);
            j.state = State::UpProbe { n, releases_before, attempts };
            self.send(id, j, FileSub::Stat { path }, out);
            return Flow::Keep;
        }
    }

    /// The first stat (`FT:11-60`, `FT:130-172`).
    fn on_stat(&mut self, id: JobId, j: &mut Job, content: &str, out: &mut Vec<Action>) -> Flow {
        let file = match RemoteFile::parse(content) {
            Ok(f) => f,
            Err(e) => return fail(e),
        };
        if j.file_only && !file.is_regular() {
            return fail(crate::ssh_page::NOT_A_FILE);
        }
        if !j.chunked {
            if file.is_folder() {
                j.state = State::Zip;
                let path = j.path.clone();
                self.send(id, j, FileSub::Zip { path }, out);
                return Flow::Keep;
            }
            if !file.is_regular() {
                return fail(not_regular(&j.path, &j.host));
            }
            return self.start_stream(id, j, file.size(), out);
        }
        let ready = if file.is_folder() {
            Ready::Zip
        } else if !file.is_regular() {
            return fail(not_regular(&j.path, &j.host));
        } else {
            match file.size() {
                Some(n) => Ready::File(n),
                None => return fail(FileError::Internal.text()),
            }
        };
        // The slot is taken after the first stat succeeds, in arrival order (Decision).
        if self.running < MAX_DOWNLOADS && self.queue.is_empty() {
            self.running += 1;
            j.holds_slot = true;
            self.begin(id, j, ready, out)
        } else {
            j.state = State::Waiting(ready);
            self.queue.push_back(id);
            Flow::Keep
        }
    }

    /// The zip's stat: the zip is fetched like a file, and the job keeps its slot.
    fn on_zip_stat(&mut self, id: JobId, j: &mut Job, content: &str, out: &mut Vec<Action>) -> Flow {
        let file = match RemoteFile::parse(content) {
            Ok(f) => f,
            Err(e) => return fail(e),
        };
        if !j.chunked {
            if !file.is_regular() {
                let zip = j.zip.clone().unwrap_or_default();
                return fail(not_regular(&zip, &j.host));
            }
            return self.start_stream(id, j, file.size(), out);
        }
        if !file.is_regular() {
            let zip = j.zip.clone().unwrap_or_default();
            return fail(not_regular(&zip, &j.host));
        }
        match file.size() {
            Some(n) => self.start_chunks(id, j, n, out),
            None => fail(FileError::Internal.text()),
        }
    }

    fn start_stream(&mut self, id: JobId, j: &mut Job, size: Option<u64>, out: &mut Vec<Action>) -> Flow {
        out.push(Action::Size { job: id, size });
        let mut c = StreamChunks { size, next: 0, pending: VecDeque::new(), arrived: HashMap::new(), received: 0, exhausted: false };
        self.issue_stream(id, j, &mut c, out);
        j.state = State::Stream(c);
        Flow::Keep
    }

    fn issue_stream(&mut self, id: JobId, j: &Job, c: &mut StreamChunks, out: &mut Vec<Action>) {
        while c.pending.len() < MAX_IN_FLIGHT && c.may_request_more() {
            let tag = self.next_tag;
            let sub = FileSub::Fetch { path: j.fetch_path.clone(), chunk: Some(Chunk { offset: c.next, size: CHUNK }), unique_id: Some(format!("{id}-{tag}")) };
            self.send(id, j, sub, out);
            c.pending.push_back(tag);
            match c.next.checked_add(CHUNK) {
                Some(n) => c.next = n,
                None => c.exhausted = true,
            }
        }
    }

    /// Pipelined 4 KiB fetches (`b1df11bf0`): up to `MAX_IN_FLIGHT` requests in flight,
    /// written strictly in offset order. Ends on the first empty or short reply, reading past
    /// `size` if the remote file grew since `stat`.
    fn on_stream(&mut self, id: JobId, j: &mut Job, mut c: StreamChunks, tag: u64, content: &str, out: &mut Vec<Action>) -> Flow {
        let bytes = match decode_fetch(content) {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        if bytes.len() as u64 > CHUNK {
            return fail(GARBAGE);
        }
        c.arrived.insert(tag, bytes);
        while let Some(&front) = c.pending.front() {
            let Some(bytes) = c.arrived.remove(&front) else { break };
            c.pending.pop_front();
            let done_chunk = bytes.is_empty() || (bytes.len() as u64) < CHUNK;
            if !bytes.is_empty() {
                c.received = c.received.saturating_add(bytes.len() as u64);
                out.push(Action::Write { job: id, bytes });
            }
            if done_chunk {
                return Flow::End(Ok(if j.zip.is_some() { Outcome::ZipOfFolder } else { Outcome::File }));
            }
            self.issue_stream(id, j, &mut c, out);
        }
        if c.exhausted && c.pending.is_empty() {
            return Flow::End(Ok(if j.zip.is_some() { Outcome::ZipOfFolder } else { Outcome::File }));
        }
        j.state = State::Stream(c);
        Flow::Keep
    }

    /// A chunk arrived: replies are taken strictly in order (`FT:180-206`).
    fn on_chunk(&mut self, id: JobId, j: &mut Job, mut c: Chunks, tag: u64, content: &str, out: &mut Vec<Action>) -> Flow {
        let bytes = match decode_fetch(content) {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        if bytes.len() as u64 > CHUNK {
            return fail(GARBAGE);
        }
        c.arrived.insert(tag, bytes);
        while let Some(&front) = c.pending.front() {
            let Some(bytes) = c.arrived.remove(&front) else { break };
            c.pending.pop_front();
            if bytes.is_empty() {
                // Empty with others pending: the file ended early. Empty for the last: it shrank.
                if !c.pending.is_empty() {
                    return fail(premature(c.received, c.size));
                }
                break;
            }
            c.received += bytes.len() as u64;
            out.push(Action::Write { job: id, bytes });
            self.issue(id, j, &mut c, out);
        }
        self.after_chunks(id, j, c, out)
    }
}

/// A folder unzip running on a worker thread: its job, the folder it lands in, and the channel
/// it answers on once.
pub struct UnzipWait {
    pub job: JobId,
    pub dest: std::path::PathBuf,
    pub rx: std::sync::mpsc::Receiver<Result<(), String>>,
}

/// What a crashed worker's job is told.
pub const UNZIP_CRASHED: &str = "Internal error";

/// Takes the answers of the finished unzips out of `waits`. A worker that ended without
/// answering (it crashed) answers `UNZIP_CRASHED` for its job, so the download slot and the
/// folder it holds are released.
pub fn drain_unzips(waits: &mut Vec<UnzipWait>) -> Vec<(JobId, std::path::PathBuf, Result<(), String>)> {
    let mut out = Vec::new();
    waits.retain(|w| match w.rx.try_recv() {
        Ok(r) => {
            out.push((w.job, w.dest.clone(), r));
            false
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => true,
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            out.push((w.job, w.dest.clone(), Err(UNZIP_CRASHED.to_string())));
            false
        }
    });
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_crashed_unzip_worker_fails_its_job() {
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (tx2, rx2) = std::sync::mpsc::channel::<Result<(), String>>();
        let (_keep, rx3) = std::sync::mpsc::channel::<Result<(), String>>();
        let mut waits = vec![
            super::UnzipWait { job: 1, dest: "a".into(), rx },
            super::UnzipWait { job: 2, dest: "b".into(), rx: rx2 },
            super::UnzipWait { job: 3, dest: "c".into(), rx: rx3 },
        ];
        drop(tx); // the worker panicked: its sender dropped without an answer
        tx2.send(Ok(())).unwrap();
        let done = super::drain_unzips(&mut waits);
        assert_eq!(done, vec![(1, "a".into(), Err(super::UNZIP_CRASHED.to_string())), (2, "b".into(), Ok(()))]);
        assert_eq!(waits.len(), 1, "a worker still running keeps waiting");
    }

    use super::*;
    use crate::ssh_files::{Chunk, GARBAGE};
    use base64::Engine;

    const P: PaneId = 7;

    fn json_file(path: &str, size: u64) -> String {
        format!(r#"{{"absolutePath":"{path}","kind":{{"file":{{"_0":{{"size":{size}}}}}}}}}"#)
    }
    fn json_folder(path: &str) -> String {
        format!(r#"{{"absolutePath":"{path}","kind":{{"folder":{{}}}}}}"#)
    }
    fn b64n(n: usize, fill: u8) -> String {
        base64::engine::general_purpose::STANDARD.encode(vec![fill; n])
    }
    fn stat(path: &str) -> FileSub {
        FileSub::Stat { path: path.into() }
    }
    fn rm(path: &str) -> FileSub {
        FileSub::Rm { path: path.into(), recursive: false }
    }
    fn stream_fetch(path: &str, offset: u64) -> FileSub {
        FileSub::Fetch { path: path.into(), chunk: Some(Chunk { offset, size: 4096 }), unique_id: None }
    }
    /// The sends in `acts` as (tag, sub); a chunked fetch's unique id is blanked.
    fn sends(acts: &[Action]) -> Vec<(u64, FileSub)> {
        acts.iter()
            .filter_map(|a| match a {
                Action::Send { tag, sub: FileSub::Fetch { path, chunk, .. }, .. } => Some((*tag, FileSub::Fetch { path: path.clone(), chunk: *chunk, unique_id: None })),
                Action::Send { tag, sub, .. } => Some((*tag, sub.clone())),
                _ => None,
            })
            .collect()
    }
    fn only_send(acts: &[Action]) -> (u64, FileSub) {
        let s = sends(acts);
        assert_eq!(s.len(), 1, "{acts:?}");
        s.into_iter().next().unwrap()
    }
    fn tag_of(acts: &[Action]) -> u64 {
        only_send(acts).0
    }
    fn done(job: JobId, result: Result<Outcome, &str>) -> Action {
        Action::Done { job, result: result.map_err(|s| s.to_string()) }
    }
    fn write(job: JobId, bytes: &[u8]) -> Action {
        Action::Write { job, bytes: bytes.to_vec() }
    }

    #[test]
    fn stream_download_follows_iterm2() {
        let mut t = Transfers::new();
        let (job, acts) = t.download(P, "/h/a.txt");
        assert_eq!(acts, [Action::Send { job, tag: 1, pane: P, sub: stat("/h/a.txt"), high: false }]);
        assert!(t.is_live(job));
        // 2500 bytes fits in one 4096-byte fetch; the short reply ends it without a second round trip.
        let acts = t.reply(job, 1, &json_file("/h/a.txt", 2500), 0);
        assert_eq!(acts.len(), 2, "{acts:?}");
        assert_eq!(acts[0], Action::Size { job, size: Some(2500) });
        assert_eq!(only_send(&acts[1..]), (2, stream_fetch("/h/a.txt", 0)));
        assert_eq!(t.reply(job, 2, &b64n(2500, 3), 0), [write(job, &[3; 2500]), done(job, Ok(Outcome::File))]);
        assert!(!t.is_live(job));
        assert_eq!(t.reply(job, 2, "", 0), [], "a reply for a finished job");
        assert_eq!(t.running(), 0, "a stream never holds a slot");

        // A folder: zip, stat the zip, pipeline-fetch it, save as a zip, remove the remote zip.
        let (job, acts) = t.download(P, "/h/d");
        let tag = tag_of(&acts);
        let acts = t.reply(job, tag, &json_folder("/h/d"), 0);
        assert_eq!(only_send(&acts), (tag + 1, FileSub::Zip { path: "/h/d".into() }));
        let acts = t.reply(job, tag + 1, "/h/.tmpab", 0);
        assert_eq!(only_send(&acts), (tag + 2, stat("/h/.tmpab")));
        let acts = t.reply(job, tag + 2, &json_file("/h/.tmpab", 3), 0);
        assert_eq!(acts[0], Action::Size { job, size: Some(3) });
        assert_eq!(only_send(&acts), (tag + 3, stream_fetch("/h/.tmpab", 0)));
        let acts = t.reply(job, tag + 3, &b64n(3, 9), 0);
        assert_eq!(acts, [write(job, &[9; 3]), done(job, Ok(Outcome::ZipOfFolder)), Action::Fire { pane: P, sub: rm("/h/.tmpab") }]);

        // The zip's fetch fails: the remote zip is removed on failure too.
        let (job, acts) = t.download(P, "/h/d");
        let tag = tag_of(&acts);
        let tag = tag_of(&t.reply(job, tag, &json_folder("/h/d"), 0));
        let tag = tag_of(&t.reply(job, tag, "/h/.tmpab", 0));
        let acts = t.reply(job, tag, &json_file("/h/.tmpab", 3), 0);
        let tag = tag_of(&acts);
        assert_eq!(t.reply(job, tag, "", 2), [done(job, Err("File not found")), Action::Fire { pane: P, sub: rm("/h/.tmpab") }]);

        // A reply longer than the fetch asked: garbage (Decision).
        let (job, acts) = t.download(P, "/h/a");
        let tag = tag_of(&acts);
        let acts = t.reply(job, tag, &json_file("/h/a", 5000), 0);
        let first_tag = sends(&acts)[0].0;
        assert_eq!(t.reply(job, first_tag, &b64n(4097, 1), 0), [done(job, Err(GARBAGE))]);

        // Errors at every step.
        let (job, acts) = t.download(P, "/h/a");
        assert_eq!(t.reply(job, tag_of(&acts), "", 2), [done(job, Err("File not found"))]);
        let (job, acts) = t.download(P, "/h/a");
        let tag = tag_of(&t.reply(job, tag_of(&acts), &json_file("/h/a", 5), 0)[1..]);
        assert_eq!(t.reply(job, tag, "", -1), [done(job, Err("Connection closed"))]);
        let (job, acts) = t.download(P, "/h/a");
        let tag = tag_of(&t.reply(job, tag_of(&acts), &json_file("/h/a", 5), 0)[1..]);
        assert_eq!(t.reply(job, tag, "@@", 0), [done(job, Err(GARBAGE))]);
        let (job, acts) = t.download(P, "/h/a");
        assert_eq!(t.reply(job, tag_of(&acts), "not json", 0), [done(job, Err(GARBAGE))]);
        // A zip answer nobody can use.
        let (job, acts) = t.download(P, "/h/d");
        let tag = tag_of(&t.reply(job, tag_of(&acts), &json_folder("/h/d"), 0));
        assert_eq!(t.reply(job, tag, "", 0), [done(job, Err(GARBAGE))]);

        // Unknown tags and jobs.
        let (job, acts) = t.download(P, "/h/a");
        let tag = tag_of(&acts);
        assert_eq!(t.reply(job, tag + 100, "", 0), []);
        assert_eq!(t.reply(job + 100, tag, "", 0), []);
        assert!(t.is_live(job));
    }

    /// Starts a chunked download of `size` bytes at `path`; its actions after the stat reply.
    fn start_chunked(t: &mut Transfers, path: &str, size: u64) -> (JobId, Vec<Action>) {
        let (job, acts) = t.download_chunked(P, path, "host");
        let tag = tag_of(&acts);
        let acts = t.reply(job, tag, &json_file(path, size), 0);
        (job, acts)
    }
    fn fetch_at(path: &str, offset: u64) -> FileSub {
        FileSub::Fetch { path: path.into(), chunk: Some(Chunk { offset, size: 4096 }), unique_id: None }
    }

    #[test]
    fn chunked_download_follows_iterm2() {
        let mut t = Transfers::new();
        let (job, acts) = t.download_chunked(P, "/h/big", "host");
        assert_eq!(acts, [Action::Send { job, tag: 1, pane: P, sub: stat("/h/big"), high: false }]);
        let acts = t.reply(job, 1, &json_file("/h/big", 40960), 0);
        assert_eq!(acts[0], Action::Size { job, size: Some(40960) });
        let s = sends(&acts);
        assert_eq!(s.len(), 8);
        for (i, (tag, sub)) in s.iter().enumerate() {
            assert_eq!((*tag, sub), (i as u64 + 2, &fetch_at("/h/big", i as u64 * 4096)));
        }
        let mut ids: Vec<String> = acts.iter().filter_map(|a| match a {
            Action::Send { sub: FileSub::Fetch { unique_id: Some(id), .. }, .. } => Some(id.clone()),
            _ => None,
        }).collect();
        assert_eq!(ids.len(), 8);
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 8, "distinct unique ids");
        assert_eq!(t.running(), 1);

        // Replies come out of order; the writes stay in order.
        assert_eq!(t.reply(job, 3, &b64n(4096, 2), 0), []);
        let acts = t.reply(job, 2, &b64n(4096, 1), 0);
        assert_eq!(acts.len(), 4, "{acts:?}");
        assert_eq!(acts[0], write(job, &[1; 4096]));
        assert_eq!(sends(&acts[1..2]), [(10, fetch_at("/h/big", 32768))]);
        assert_eq!(acts[2], write(job, &[2; 4096]));
        assert_eq!(sends(&acts[3..4]), [(11, fetch_at("/h/big", 36864))]);
        // Tags 4..=11 remain; answer them in reverse.
        let mut written = vec![];
        let mut all: Vec<Action> = vec![];
        for tag in (4..=11u64).rev() {
            all.extend(t.reply(job, tag, &b64n(4096, tag as u8), 0));
        }
        for a in &all {
            if let Action::Write { bytes, .. } = a {
                written.push(bytes[0]);
            }
        }
        assert_eq!(written, (4..=11u8).collect::<Vec<_>>(), "offset order");
        assert_eq!(all.last(), Some(&done(job, Ok(Outcome::File))));
        assert_eq!(all.iter().filter(|a| matches!(a, Action::Done { .. })).count(), 1);
        assert_eq!(t.running(), 0);
        assert!(!t.is_live(job));

        // Sizes that are not a whole window.
        let (_, acts) = start_chunked(&mut t, "/h/b", 8192);
        assert_eq!(sends(&acts).len(), 2);
        let (job, acts) = start_chunked(&mut t, "/h/c", 5000);
        assert_eq!(sends(&acts).iter().map(|(_, s)| s.clone()).collect::<Vec<_>>(), [fetch_at("/h/c", 0), fetch_at("/h/c", 4096)]);
        let second = sends(&acts)[1].0;
        let acts = t.reply(job, sends(&acts)[0].0, &b64n(4096, 1), 0);
        assert_eq!(acts, [write(job, &[1; 4096])]);
        let acts = t.reply(job, second, &b64n(904, 2), 0);
        assert_eq!(acts, [write(job, &[2; 904]), done(job, Ok(Outcome::File))]);

        // Size 0: no fetch.
        let (job, acts) = start_chunked(&mut t, "/h/z", 0);
        assert_eq!(acts, [Action::Size { job, size: Some(0) }, done(job, Ok(Outcome::File))]);

        // An empty chunk before the end.
        let (job, acts) = start_chunked(&mut t, "/h/p", 40960);
        let first = sends(&acts)[0].0;
        assert_eq!(t.reply(job, first, &b64n(4096, 1), 0)[0], write(job, &[1; 4096]));
        let acts = t.reply(job, first + 1, "", 0);
        assert_eq!(acts, [done(job, Err("Download ended prematurely (received 4096 of 40960 bytes)"))]);
        assert_eq!(t.reply(job, first + 2, &b64n(4096, 1), 0), []);

        // An empty reply for the last pending fetch is accepted.
        let (job, acts) = start_chunked(&mut t, "/h/s", 5000);
        let first = sends(&acts)[0].0;
        assert_eq!(t.reply(job, first, &b64n(4096, 1), 0), [write(job, &[1; 4096])]);
        assert_eq!(t.reply(job, first + 1, "", 0), [done(job, Ok(Outcome::File))]);

        // A chunk longer than asked: garbage.
        let (job, acts) = start_chunked(&mut t, "/h/g", 40960);
        let first = sends(&acts)[0].0;
        assert_eq!(t.reply(job, first, &b64n(4097, 1), 0), [done(job, Err(GARBAGE))]);
        assert_eq!(t.reply(job, first + 1, &b64n(4096, 1), 0), []);

        // Not a regular file; no size.
        let (job, acts) = t.download_chunked(P, "/h/l", "host");
        let acts = t.reply(job, tag_of(&acts), r#"{"absolutePath":"/h/l","kind":{"symlink":{"_0":"/etc"}}}"#, 0);
        assert_eq!(acts, [done(job, Err("/h/l on host is not a regular file"))]);
        let (job, acts) = t.download_chunked(P, "/h/n", "host");
        let acts = t.reply(job, tag_of(&acts), r#"{"absolutePath":"/h/n","kind":{"file":{"_0":{}}}}"#, 0);
        assert_eq!(acts, [done(job, Err("Internal error"))]);
        assert_eq!(t.running(), 1, "only the 8192 byte download of /h/b still runs");
    }

    /// 13x8 review I2: a page's job stops at the first stat unless the path is a regular file; no `Zip`
    /// is ever sent for it, while the same folder through `download` still zips.
    #[test]
    fn a_page_job_never_zips_a_folder() {
        let mut t = Transfers::new();
        let (job, acts) = t.download_file_only(P, "/h/d");
        assert_eq!(acts, [Action::Send { job, tag: 1, pane: P, sub: stat("/h/d"), high: false }]);
        let acts = t.reply(job, 1, &json_folder("/h/d"), 0);
        assert_eq!(acts, [done(job, Err(crate::ssh_page::NOT_A_FILE))], "{acts:?}");
        assert!(!t.is_live(job));
        let (job, acts) = t.download_file_only(P, "/h/a.txt");
        let acts = t.reply(job, tag_of(&acts), &json_file("/h/a.txt", 5), 0);
        assert_eq!(acts[0], Action::Size { job, size: Some(5) }, "a regular file streams as before");
        let (job, acts) = t.download(P, "/h/d");
        let acts = t.reply(job, tag_of(&acts), &json_folder("/h/d"), 0);
        assert!(matches!(only_send(&acts).1, FileSub::Zip { .. }), "the Downloads path still zips a folder");
    }

    #[test]
    fn chunked_folder_follows_iterm2() {
        let mut t = Transfers::new();
        let (job, acts) = t.download_chunked(P, "/h/d", "host");
        let acts = t.reply(job, tag_of(&acts), &json_folder("/h/d"), 0);
        let (tag, sub) = only_send(&acts);
        assert_eq!(sub, FileSub::Zip { path: "/h/d".into() });
        let (tag, sub) = only_send(&t.reply(job, tag, "/h/.z", 0));
        assert_eq!(sub, stat("/h/.z"));
        let acts = t.reply(job, tag, &json_file("/h/.z", 5), 0);
        assert_eq!(acts[0], Action::Size { job, size: Some(5) });
        let (tag, sub) = only_send(&acts);
        assert_eq!(sub, fetch_at("/h/.z", 0));
        assert_eq!(t.reply(job, tag, &b64n(5, 4), 0), [write(job, &[4; 5]), Action::Unzip { job }]);
        assert!(t.is_live(job));
        assert_eq!(t.running(), 1, "unzipping holds the slot");
        assert_eq!(t.unzipped(job, Ok(())), [Action::Fire { pane: P, sub: rm("/h/.z") }, done(job, Ok(Outcome::Directory))]);
        assert_eq!(t.running(), 0);
        assert_eq!(t.unzipped(job, Ok(())), [], "a second answer");

        // A bad zip.
        let (job, acts) = t.download_chunked(P, "/h/d", "host");
        let tag = tag_of(&t.reply(job, tag_of(&acts), &json_folder("/h/d"), 0));
        let tag = tag_of(&t.reply(job, tag, "/h/.z", 0));
        let tag = tag_of(&t.reply(job, tag, &json_file("/h/.z", 5), 0));
        t.reply(job, tag, &b64n(5, 4), 0);
        assert_eq!(t.unzipped(job, Err("bad zip".into())), [Action::Fire { pane: P, sub: rm("/h/.z") }, done(job, Err("bad zip"))]);

        // The zip's fetch fails.
        let (job, acts) = t.download_chunked(P, "/h/d", "host");
        let tag = tag_of(&t.reply(job, tag_of(&acts), &json_folder("/h/d"), 0));
        let tag = tag_of(&t.reply(job, tag, "/h/.z", 0));
        let tag = tag_of(&t.reply(job, tag, &json_file("/h/.z", 5), 0));
        assert_eq!(t.reply(job, tag, "", 2), [Action::Fire { pane: P, sub: rm("/h/.z") }, done(job, Err("File not found"))]);
        assert_eq!(t.running(), 0);

        // The zip itself fails (status 2 = ENOENT -> File not found; status 1 = EACCES -> Permission denied).
        let (job, acts) = t.download_chunked(P, "/h/d", "host");
        let tag = tag_of(&t.reply(job, tag_of(&acts), &json_folder("/h/d"), 0));
        assert_eq!(t.reply(job, tag, "", 2), [done(job, Err("File not found"))]);
        let (job, acts) = t.download_chunked(P, "/h/d", "host");
        let tag = tag_of(&t.reply(job, tag_of(&acts), &json_folder("/h/d"), 0));
        assert_eq!(t.reply(job, tag, "", 1), [done(job, Err("You don\u{2019}t have permission to access this file on the remote host."))]);
        assert_eq!(t.running(), 0);
    }

    #[test]
    fn downloads_queue_follows_iterm2() {
        let mut t = Transfers::new();
        let mut jobs = vec![];
        let mut fetches = vec![];
        for i in 0..3 {
            let (job, acts) = t.download_chunked(P, &format!("/h/f{i}"), "host");
            let acts = t.reply(job, tag_of(&acts), &json_file(&format!("/h/f{i}"), 4096), 0);
            jobs.push(job);
            fetches.push(sends(&acts));
        }
        assert_eq!(fetches[0].len(), 1);
        assert_eq!(fetches[1].len(), 1);
        assert_eq!(fetches[2].len(), 0, "no slot");
        assert_eq!(t.running(), 2);
        let acts = t.reply(jobs[0], fetches[0][0].0, &b64n(4096, 1), 0);
        assert_eq!(acts[0], write(jobs[0], &[1; 4096]));
        assert_eq!(acts[1], done(jobs[0], Ok(Outcome::File)));
        assert!(acts.contains(&Action::Size { job: jobs[2], size: Some(4096) }));
        assert_eq!(sends(&acts).len(), 1);
        assert_eq!(sends(&acts)[0].1, fetch_at("/h/f2", 0));
        assert_eq!(t.running(), 2);

        // Two folders at once both reach their zip fetches.
        let mut t = Transfers::new();
        let mut zips = vec![];
        for i in 0..2 {
            let (job, acts) = t.download_chunked(P, &format!("/h/d{i}"), "host");
            let tag = tag_of(&t.reply(job, tag_of(&acts), &json_folder(&format!("/h/d{i}")), 0));
            let tag = tag_of(&t.reply(job, tag, &format!("/h/.z{i}"), 0));
            let acts = t.reply(job, tag, &json_file(&format!("/h/.z{i}"), 4096), 0);
            zips.push(sends(&acts));
        }
        assert_eq!(zips[0][0].1, fetch_at("/h/.z0", 0));
        assert_eq!(zips[1][0].1, fetch_at("/h/.z1", 0));
        assert_eq!(t.running(), 2);

        // A third folder waits for a slot before its zip.
        let (job3, acts) = t.download_chunked(P, "/h/d2", "host");
        assert_eq!(t.reply(job3, tag_of(&acts), &json_folder("/h/d2"), 0), []);
        assert_eq!(t.running(), 2);

        // Single streams never wait.
        let (_, acts) = t.download(P, "/h/s");
        assert_eq!(acts.len(), 1);
        assert_eq!(t.running(), 2);
    }

    #[test]
    fn hostile_sizes_never_allocate() {
        // A claimed size of u64::MAX only bounds the window: eight fetches, no buffer sized by it.
        let mut t = Transfers::new();
        let (job, acts) = start_chunked(&mut t, "/h/huge", u64::MAX);
        assert_eq!(sends(&acts).len(), 8);
        assert_eq!(acts[0], Action::Size { job, size: Some(u64::MAX) });
        // Offsets near the end of u64 do not overflow.
        let (job, acts) = start_chunked(&mut t, "/h/edge", u64::MAX - 1);
        assert_eq!(sends(&acts).len(), 8);
        assert!(t.is_live(job));
        // Single stream: only the claimed size is reported.
        let (job, acts) = t.download(P, "/h/a");
        let acts = t.reply(job, tag_of(&acts), &json_file("/h/a", u64::MAX), 0);
        assert_eq!(acts[0], Action::Size { job, size: Some(u64::MAX) });
    }

    #[test]
    fn a_local_failure_ends_the_job() {
        let mut t = Transfers::new();
        // A remote claiming u64::MAX: eight fetches out, then the local side fails the job.
        let (a, acts) = start_chunked(&mut t, "/h/a", u64::MAX);
        let a_tags: Vec<u64> = sends(&acts).iter().map(|(tag, _)| *tag).collect();
        let (b, _) = start_chunked(&mut t, "/h/b", u64::MAX);
        // A third waits for a slot.
        let (c, acts) = t.download_chunked(P, "/h/c", "host");
        assert_eq!(t.reply(c, tag_of(&acts), &json_file("/h/c", 10), 0), []);
        assert_eq!(t.running(), 2);
        let acts = t.fail(a, "Not enough space on the drive");
        assert_eq!(acts[0], done(a, Err("Not enough space on the drive")));
        assert_eq!(acts.len(), 3, "{acts:?}");
        assert_eq!(acts[1], Action::Size { job: c, size: Some(10) });
        assert_eq!(only_send(&acts).1, fetch_at("/h/c", 0), "the queued job takes the slot");
        assert!(!t.is_live(a) && t.is_live(b) && t.is_live(c));
        assert_eq!(t.running(), 2);
        // Replies still on the way are ignored; a second fail is nothing.
        for tag in a_tags {
            assert_eq!(t.reply(a, tag, &b64n(4096, 1), 0), []);
        }
        assert_eq!(t.fail(a, "again"), []);
        assert_eq!(t.fail(b, "x"), [done(b, Err("x"))]);
        // A folder job fails with its remote zip removed first.
        let (job, acts) = t.download_chunked(P, "/h/d", "host");
        let tag = tag_of(&t.reply(job, tag_of(&acts), &json_folder("/h/d"), 0));
        t.reply(job, tag, "/h/.tmpzz", 0);
        assert_eq!(t.fail(job, "y"), [Action::Fire { pane: P, sub: rm("/h/.tmpzz") }, done(job, Err("y"))]);
    }

    #[test]
    fn unsized_streams_are_bounded_by_free_space() {
        assert!(has_room(RESERVE + 1024, 1024));
        assert!(!has_room(RESERVE + 1023, 1024));
        assert!(!has_room(RESERVE, 1));
        assert!(!has_room(u64::MAX, u64::MAX), "no overflow");
    }

    fn append(temp: &str, n: usize) -> FileSub {
        FileSub::Append { path: temp.into(), content: vec![b'x'; n] }
    }
    fn mv(source: &str, dest: &str) -> FileSub {
        FileSub::Mv { source: source.into(), dest: dest.into() }
    }

    #[test]
    fn upload_follows_iterm2() {
        let mut t = Transfers::new();
        let temp = "/tmp/f.uploading-U1";
        // 35_000 bytes -> 16384 + 16384 + 2232 (120de33b4: 16 KiB upload chunks).
        let (job, acts) = t.upload(P, "/tmp/f", vec![b'x'; 35_000], "U1");
        assert_eq!(upload_temp("/tmp/f", "U1"), temp);
        let (tag, sub) = only_send(&acts);
        assert_eq!(sub, FileSub::Create { path: temp.into(), content: vec![] });
        let (tag, sub) = only_send(&t.reply(job, tag, "", 0));
        assert_eq!(sub, append(temp, 16_384));
        let acts = t.reply(job, tag, "", 0);
        assert_eq!(acts[0], Action::Sent { job, bytes: 16_384 });
        let (tag, sub) = only_send(&acts);
        assert_eq!(sub, append(temp, 16_384));
        let acts = t.reply(job, tag, "", 0);
        assert_eq!(acts[0], Action::Sent { job, bytes: 16_384 });
        let (tag, sub) = only_send(&acts);
        assert_eq!(sub, append(temp, 2232));
        let acts = t.reply(job, tag, "", 0);
        assert_eq!(acts[0], Action::Sent { job, bytes: 2232 });
        let (tag, sub) = only_send(&acts);
        assert_eq!(sub, stat("/tmp/f"));
        // Taken: the next name.
        let (tag, sub) = only_send(&t.reply(job, tag, &json_file("/tmp/f", 1), 0));
        assert_eq!(sub, stat("/tmp/f (2)"));
        // Free (status 2 = ENOENT): the move.
        let (tag, sub) = only_send(&t.reply(job, tag, "", 2));
        assert_eq!(sub, mv(temp, "/tmp/f (2)"));
        // The mv reply's content is ignored, junk or the framer's stat JSON.
        let mut again = Transfers::new();
        let (j2, a2) = again.upload(P, "/tmp/f", vec![], "U1");
        let (tg, _) = only_send(&a2);
        let (tg, sub) = only_send(&again.reply(j2, tg, "", 0));
        assert_eq!(sub, stat("/tmp/f"), "an empty upload goes from create to stat");
        let (tg, sub) = only_send(&again.reply(j2, tg, "", 2));
        assert_eq!(sub, mv(temp, "/tmp/f"), "only definite ENOENT (status 2) counts as free");
        assert_eq!(again.reply(j2, tg, "junk", 0), [done(j2, Ok(Outcome::Uploaded { remote_name: "/tmp/f".into() }))]);
        let json = r#"{"absolutePath":"/tmp/f (2)","kind":{"file":{"_0":{"size":35000}}}}"#;
        assert_eq!(t.reply(job, tag, json, 0), [done(job, Ok(Outcome::Uploaded { remote_name: "/tmp/f (2)".into() }))]);
        assert!(!t.is_live(job));
    }

    #[test]
    fn upload_failures_follow_iterm2() {
        let temp = "/tmp/f.uploading-U1";
        let failed = |job, why: &str| [Action::Fire { pane: P, sub: rm(temp) }, done(job, Err(why))];
        // Create status 1 (EACCES -> upload permission denied), append -1, mv status 2 (ENOENT -> File not found).
        let mut t = Transfers::new();
        let (job, acts) = t.upload(P, "/tmp/f", vec![b'x'; 10], "U1");
        let (tag, _) = only_send(&acts);
        assert_eq!(t.reply(job, tag, "", 1), failed(job, FileError::PermissionDenied.transfer_failure_reason(false)));
        let (job, acts) = t.upload(P, "/tmp/f", vec![b'x'; 10], "U1");
        let (tag, _) = only_send(&acts);
        let (tag, _) = only_send(&t.reply(job, tag, "", 0));
        assert_eq!(t.reply(job, tag, "", -1), failed(job, "Connection closed"));
        let (job, acts) = t.upload(P, "/tmp/f", vec![], "U1");
        let (tag, _) = only_send(&acts);
        let (tag, _) = only_send(&t.reply(job, tag, "", 0));
        let (tag, _) = only_send(&t.reply(job, tag, "", 2));
        assert_eq!(t.reply(job, tag, "", 2), failed(job, "File not found"));
        // Every name taken: exactly 100 stats.
        let (job, acts) = t.upload(P, "/tmp/f", vec![], "U1");
        let (tag, _) = only_send(&acts);
        let (mut tag, mut sub) = only_send(&t.reply(job, tag, "", 0));
        let mut asked = vec![];
        let end = loop {
            let FileSub::Stat { path } = &sub else { panic!("{sub:?}") };
            asked.push(path.clone());
            let acts = t.reply(job, tag, &json_file(path, 1), 0);
            if sends(&acts).is_empty() {
                break acts;
            }
            (tag, sub) = only_send(&acts);
        };
        assert_eq!(asked.len(), 100);
        assert_eq!((asked[0].as_str(), asked[1].as_str(), asked[99].as_str()), ("/tmp/f", "/tmp/f (2)", "/tmp/f (100)"));
        assert_eq!(end, failed(job, TOO_MANY));
        assert_eq!(TOO_MANY, "Too many iterations to find a valid file name on remote host for upload");
    }

    #[test]
    fn a_local_failure_removes_the_upload_temp() {
        let mut t = Transfers::new();
        let (job, _) = t.upload(P, "/tmp/f", vec![b'x'; 10], "U1");
        assert_eq!(t.fail(job, "x"), [Action::Fire { pane: P, sub: rm("/tmp/f.uploading-U1") }, done(job, Err("x"))]);
    }

    #[test]
    fn downloads_pipeline_4_kib_requests() {
        // Both download paths (single-stream Win-click and chunked Download Files) pipeline
        // up to MAX_IN_FLIGHT (8) requests of 4096 bytes and write in offset order.
        let mut t = Transfers::new();
        let size = 4096 * 10 + 123;
        let (job, acts) = t.download(P, "/h/big.bin");
        let acts = t.reply(job, tag_of(&acts), &json_file("/h/big.bin", size), 0);
        let initial = sends(&acts);
        assert_eq!(initial.len(), 8);
        for (i, (_, sub)) in initial.iter().enumerate() {
            assert_eq!(*sub, fetch_at("/h/big.bin", i as u64 * 4096));
        }

        // Answer second chunk before first: buffered until first arrives, then both write in order.
        assert_eq!(t.reply(job, initial[1].0, &b64n(4096, 2), 0), []);
        let acts = t.reply(job, initial[0].0, &b64n(4096, 1), 0);
        assert_eq!(acts[0], write(job, &[1; 4096]));
        assert_eq!(acts[2], write(job, &[2; 4096]));
        let next_sends = sends(&acts);
        assert_eq!(next_sends.len(), 2);
        assert_eq!(next_sends[0].1, fetch_at("/h/big.bin", 8 * 4096));
        assert_eq!(next_sends[1].1, fetch_at("/h/big.bin", 9 * 4096));

        // Answer remaining chunks; chunk 10 at offset 40960 is short (123 bytes) and finishes.
        let mut remaining_tags: Vec<(u64, u8)> = initial[2..].iter().enumerate().map(|(i, (tg, _))| (*tg, (i + 3) as u8)).collect();
        remaining_tags.push((next_sends[0].0, 9));
        remaining_tags.push((next_sends[1].0, 10));
        let mut all = Vec::new();
        for (tg, fill) in remaining_tags {
            all.extend(t.reply(job, tg, &b64n(4096, fill), 0));
        }
        let final_send = sends(&all);
        assert_eq!(final_send.len(), 1);
        assert_eq!(final_send[0].1, fetch_at("/h/big.bin", 10 * 4096));
        let end_acts = t.reply(job, final_send[0].0, &b64n(123, 11), 0);
        assert_eq!(end_acts, [write(job, &[11; 123]), done(job, Ok(Outcome::File))]);
        assert!(!t.is_live(job));

        // Unknown size (file stat without size) and file that grew past stat size both read to EOF.
        let (job, acts) = t.download(P, "/h/grow");
        let acts = t.reply(job, tag_of(&acts), &json_file("/h/grow", 4096), 0);
        let s = sends(&acts);
        assert_eq!(s.len(), 2, "requests offset 0 and expected end 4096");
        let a1 = t.reply(job, s[0].0, &b64n(4096, 1), 0);
        assert_eq!(a1[0], write(job, &[1; 4096]));
        let a2 = t.reply(job, s[1].0, &b64n(4096, 2), 0);
        assert_eq!(a2[0], write(job, &[2; 4096]));
        let more = sends(&a2);
        assert!(!more.is_empty(), "file grew past 4096 so fetching continues");
        let end = t.reply(job, more[0].0, &b64n(50, 3), 0);
        assert_eq!(end, [write(job, &[3; 50]), done(job, Ok(Outcome::File))]);

        // Exact multiple of 4096 ends cleanly on empty reply.
        let (job, acts) = t.download(P, "/h/exact");
        let acts = t.reply(job, tag_of(&acts), &json_file("/h/exact", 4096), 0);
        let s = sends(&acts);
        assert_eq!(s.len(), 2);
        assert_eq!(t.reply(job, s[0].0, &b64n(4096, 5), 0)[0], write(job, &[5; 4096]));
        assert_eq!(t.reply(job, s[1].0, "", 0), [done(job, Ok(Outcome::File))]);

        // Unknown size file pipelines up to 8 requests and ends on short/empty chunk.
        let (job, acts) = t.download(P, "/h/nosize");
        let acts = t.reply(job, tag_of(&acts), r#"{"absolutePath":"/h/nosize","kind":{"file":{"_0":{}}}}"#, 0);
        let s = sends(&acts);
        assert_eq!(s.len(), 8);
        assert_eq!(t.reply(job, s[0].0, &b64n(100, 7), 0), [write(job, &[7; 100]), done(job, Ok(Outcome::File))]);
    }

    #[test]
    fn same_named_uploads_get_distinct_names() {
        let mut t = Transfers::new();
        let (j1, a1) = t.upload(P, "/remote/x.txt", vec![1], "U1");
        let (j2, a2) = t.upload(P, "/remote/x.txt", vec![2], "U2");

        // Advance both past Create + Append to their initial Stat("/remote/x.txt").
        let (tg1, _) = only_send(&a1);
        let (tg1, _) = only_send(&t.reply(j1, tg1, "", 0));
        let (tg1, s1) = only_send(&t.reply(j1, tg1, "", 0));
        assert_eq!(s1, stat("/remote/x.txt"));

        let (tg2, _) = only_send(&a2);
        let (tg2, _) = only_send(&t.reply(j2, tg2, "", 0));
        let (tg2, s2) = only_send(&t.reply(j2, tg2, "", 0));
        assert_eq!(s2, stat("/remote/x.txt"));

        // First receives ENOENT -> reserves "/remote/x.txt" and issues Mv.
        let (mv1, s_mv1) = only_send(&t.reply(j1, tg1, "", 2));
        assert_eq!(s_mv1, mv("/remote/x.txt.uploading-U1", "/remote/x.txt"));

        // Second receives ENOENT while first still holds "/remote/x.txt" -> advances to "/remote/x.txt (2)".
        let (tg2, s_next2) = only_send(&t.reply(j2, tg2, "", 2));
        assert_eq!(s_next2, stat("/remote/x.txt (2)"));
        let (mv2, s_mv2) = only_send(&t.reply(j2, tg2, "", 2));
        assert_eq!(s_mv2, mv("/remote/x.txt.uploading-U2", "/remote/x.txt (2)"));

        // Both complete with distinct remote names.
        assert_eq!(t.reply(j1, mv1, "", 0), [done(j1, Ok(Outcome::Uploaded { remote_name: "/remote/x.txt".into() }))]);
        assert_eq!(t.reply(j2, mv2, "", 0), [done(j2, Ok(Outcome::Uploaded { remote_name: "/remote/x.txt (2)".into() }))]);

        // Stale check retry: j4's stat is in flight while j3 claims and releases "/remote/y.txt".
        let (j3, a3) = t.upload(P, "/remote/y.txt", vec![], "U3");
        let (j4, a4) = t.upload(P, "/remote/y.txt", vec![], "U4");
        let (tg3, _) = only_send(&a3);
        let (tg3, _) = only_send(&t.reply(j3, tg3, "", 0));
        let (tg4, _) = only_send(&a4);
        let (tg4, _) = only_send(&t.reply(j4, tg4, "", 0));
        let (mv3, _) = only_send(&t.reply(j3, tg3, "", 2));
        t.reply(j3, mv3, "", 0); // releases "/remote/y.txt" and bumps upload_releases

        // j4's pre-release ENOENT must re-check "/remote/y.txt" instead of overwriting!
        let (tg4, retry_sub) = only_send(&t.reply(j4, tg4, "", 2));
        assert_eq!(retry_sub, stat("/remote/y.txt"));
        let (tg4, next_sub) = only_send(&t.reply(j4, tg4, &json_file("/remote/y.txt", 0), 0));
        assert_eq!(next_sub, stat("/remote/y.txt (2)"));
        let (mv4, sub_mv4) = only_send(&t.reply(j4, tg4, "", 2));
        assert_eq!(sub_mv4, mv("/remote/y.txt.uploading-U4", "/remote/y.txt (2)"));
        assert_eq!(t.reply(j4, mv4, "", 0), [done(j4, Ok(Outcome::Uploaded { remote_name: "/remote/y.txt (2)".into() }))]);
    }

    #[test]
    fn an_upload_never_overwrites_when_the_check_fails() {
        for (status, reason) in [
            (-1, "Connection closed"),
            (1, "You don\u{2019}t have permission to access this file on the remote host."),
            (3, "Part of the path on the remote host is not a folder."),
            (100, "The file operation failed on the remote host"),
            (crate::ssh_files::OVERRUN_STATUS, GARBAGE),
        ] {
            let mut t = Transfers::new();
            let (job, acts) = t.upload(P, "/tmp/secret.txt", vec![], "U1");
            let (tg, _) = only_send(&acts);
            let (tg, sub) = only_send(&t.reply(job, tg, "", 0));
            assert_eq!(sub, stat("/tmp/secret.txt"));
            let acts = t.reply(job, tg, "", status);
            assert!(
                !acts.iter().any(|a| matches!(a, Action::Send { sub: FileSub::Mv { .. }, .. })),
                "status {status} must never move onto /tmp/secret.txt"
            );
            assert_eq!(
                acts,
                [
                    Action::Fire { pane: P, sub: rm("/tmp/secret.txt.uploading-U1") },
                    done(job, Err(&name_check_failed("/tmp/secret.txt", reason))),
                ],
                "status {status}"
            );
            assert!(acts.iter().any(|a| matches!(a, Action::Done { result: Err(e), .. } if e.contains("secret.txt") && e.contains(reason))));
        }
    }

    #[test]
    fn a_failed_download_leaves_no_hidden_file() {
        // Engine cleanup: remote zip is removed on failure or cancellation, and late replies are ignored.
        let mut t = Transfers::new();
        let (job, acts) = t.download(P, "/h/d");
        let tag = tag_of(&t.reply(job, tag_of(&acts), &json_folder("/h/d"), 0));
        let tag = tag_of(&t.reply(job, tag, "/h/.zip1", 0));
        let acts = t.reply(job, tag, &json_file("/h/.zip1", 8192), 0);
        let first = sends(&acts)[0].0;
        let acts = t.reply(job, first, "", 1);
        assert_eq!(
            acts,
            [
                done(job, Err(FileError::PermissionDenied.transfer_failure_reason(true))),
                Action::Fire { pane: P, sub: rm("/h/.zip1") },
            ]
        );
        assert_eq!(t.reply(job, first + 1, &b64n(4096, 1), 0), []);

        // Local hidden temp file cleanup: finish_with removes `.Termurion.<UUID>` on quarantine or move failure.
        let td = crate::test_tmp::TempDir::new("dl-cleanup");
        std::fs::create_dir_all(td.path()).unwrap();
        let temp = td.join(crate::ssh_local::temp_name("TEST1"));
        std::fs::write(&temp, b"partial").unwrap();
        let missing_dest = td.join("nonexistent_dir").join("final.bin");
        let err = crate::ssh_local::finish_with(&temp, &missing_dest, "ssh://h/final.bin", &|_, _| Ok(())).unwrap_err();
        assert!(err.contains("couldn\u{2019}t be saved as"), "{err}");
        assert!(!temp.exists(), "temp file must be removed when move fails");

        let temp2 = td.join(crate::ssh_local::temp_name("TEST2"));
        std::fs::write(&temp2, b"partial").unwrap();
        let ok_dest = td.join("final.bin");
        let err2 = crate::ssh_local::finish_with(&temp2, &ok_dest, "ssh://h/final.bin", &|_, _| Err(std::io::Error::other("denied"))).unwrap_err();
        assert_eq!(err2, crate::ssh_local::FAILED_TO_QUARANTINE);
        assert!(!temp2.exists(), "temp file must be removed when quarantine fails");
        assert!(!ok_dest.exists());

        // finish_with / finish_no_replace also remove temp when judge_io(final_path) fails, and sanitize final_path in error text.
        let temp3 = td.join(crate::ssh_local::temp_name("TEST3"));
        std::fs::write(&temp3, b"partial").unwrap();
        assert!(crate::ssh_local::finish_with(&temp3, std::path::Path::new("relative.bin"), "ssh://h/f", &|_, _| Ok(())).is_err());
        assert!(!temp3.exists(), "temp file must be removed when final_path fails judge_io");

        let temp4 = td.join(crate::ssh_local::temp_name("TEST4"));
        std::fs::write(&temp4, b"partial").unwrap();
        assert!(matches!(crate::ssh_local::finish_no_replace(&temp4, std::path::Path::new("relative.bin"), "ssh://h/f", &|_, _| Ok(())), Err(crate::ssh_local::NoReplace::Failed(_))));
        assert!(!temp4.exists(), "temp file must be removed by finish_no_replace when final_path fails judge_io");

        let temp5 = td.join(crate::ssh_local::temp_name("TEST5"));
        std::fs::write(&temp5, b"partial").unwrap();
        let dirty_dest = td.join("nonexistent_dir").join("evil\u{202e}txt\n");
        let err5 = crate::ssh_local::finish_with(&temp5, &dirty_dest, "ssh://h/evil", &|_, _| Ok(())).unwrap_err();
        assert!(!err5.contains('\u{202e}') && !err5.contains('\n'), "{err5:?}");
        assert!(!temp5.exists());
    }

    #[test]
    fn a_folder_download_reports_left_out_files() {
        let mut t = Transfers::new();
        let (job, acts) = t.download_chunked(P, "/h/d", "host");
        let tag = tag_of(&t.reply(job, tag_of(&acts), &json_folder("/h/d"), 0));
        let acts = t.reply(job, tag, r#"{"path":"/h/.z","skipped":2,"examples":["secret.txt","priv/"]}"#, 0);
        assert_eq!(acts[0], Action::Note { job, note: "\u{201c}secret.txt\u{201d} and \u{201c}priv/\u{201d} couldn\u{2019}t be read and were left out.".into() });
        let (tag, sub) = only_send(&acts);
        assert_eq!(sub, stat("/h/.z"));
        let acts = t.reply(job, tag, &json_file("/h/.z", 5), 0);
        let tag = tag_of(&acts);
        assert_eq!(t.reply(job, tag, &b64n(5, 4), 0), [write(job, &[4; 5]), Action::Unzip { job }]);
        assert_eq!(t.unzipped(job, Ok(())), [Action::Fire { pane: P, sub: rm("/h/.z") }, done(job, Ok(Outcome::Directory))]);

        // Win-click single-stream path also reports omitted files via Action::Note.
        let (job2, acts2) = t.download(P, "/h/d2");
        let tag2 = tag_of(&t.reply(job2, tag_of(&acts2), &json_folder("/h/d2"), 0));
        let acts2 = t.reply(job2, tag2, r#"{"path":"/h/.z2","skipped":1,"examples":["a\u202eb"]}"#, 0);
        assert!(matches!(&acts2[0], Action::Note { job: j, note } if *j == job2 && !note.contains('\u{202e}') && note.contains("left out")));
    }

    #[test]
    fn failure_notifications_name_file_and_reason() {
        let mut t = Transfers::new();
        let (job, acts) = t.download(P, "/h/secret.txt");
        let acts = t.reply(job, tag_of(&acts), &json_file("/h/secret.txt", 10), 0);
        let acts = t.reply(job, sends(&acts)[0].0, "", 1);
        let reason = match &acts[0] {
            Action::Done { result: Err(why), .. } => why.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(reason, "The file couldn\u{2019}t be read because you don\u{2019}t have permission to read it on the remote host.");
        assert_eq!(crate::ssh_local::download_failed("secret.txt"), "Download failed for \u{201c}secret.txt\u{201d}.");
        assert_eq!(crate::ssh_local::download_failed(""), "Download failed for \u{201c}Unnamed file\u{201d}.");
        assert_eq!(crate::ssh_local::upload_failed("up.bin"), "Upload failed for \u{201c}up.bin\u{201d}.");
        assert_eq!(crate::ssh_local::upload_failed(""), "Upload failed for \u{201c}Unnamed file\u{201d}.");
    }
}
