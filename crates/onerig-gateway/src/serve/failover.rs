//! Failing over across a group's members (design sections 4.2, 4.3, 4.4
//! and 4.5): choosing the ready members, trying them in order, applying what
//! each answer says, and the answer for a whole group that is out.

use std::time::Instant;

use crate::config::{Group, Member, Upstream};
use crate::reply::{self, Refusal, refusal};
use crate::route::Shape;
use crate::state::{self, GroupOut, MemberId};
use crate::verdict::{self, SERVER_COOL_MS, Verdict};

use super::stream::{
    self, Held, StreamEnd, end_chunks, end_word, write_chunk, write_head, write_whole,
};
use super::{
    Inbound, Shared, Tried, Unread, header, is_event_stream, passed_response_headers, read_answer,
    refuse, send,
};

/// One member that has its key, with the id its state is kept under.
#[derive(Debug, Clone)]
pub(super) struct Candidate<'a> {
    pub(super) member: Member,
    pub(super) upstream: Upstream,
    pub(super) key: Option<&'a str>,
    key_id: String,
    id: MemberId,
}

/// The group's members that have their key, in listed order.
pub(super) fn keyed_members<'a>(shared: &'a Shared, group: &Group) -> Vec<Candidate<'a>> {
    group
        .members
        .iter()
        .filter_map(|member| {
            let upstream = shared.config.upstreams.get(&member.upstream)?.clone();
            let key = match upstream.key_env.as_deref() {
                None => None,
                Some(variable) => Some(shared.keys.by_env.get(variable)?.as_str()),
            };
            Some(Candidate {
                key_id: state::key_id(&upstream),
                id: MemberId {
                    upstream: upstream.name.clone(),
                    model: member.model.clone(),
                },
                member: member.clone(),
                upstream,
                key,
            })
        })
        .collect()
}

/// The keyed members that are ready now.
pub(super) fn ready_candidates<'a>(
    shared: &Shared,
    keyed: &[Candidate<'a>],
    now_ms: u64,
) -> Vec<Candidate<'a>> {
    let states = shared.states();
    keyed
        .iter()
        .filter(|candidate| states.is_ready(&candidate.key_id, &candidate.id, now_ms))
        .cloned()
        .collect()
}

/// `ready` with the conversation's member first when it is among them; the
/// others keep their listed order (design section 4.2).
pub(super) fn in_conversation_order<'a>(
    mut ready: Vec<Candidate<'a>>,
    member: Option<&MemberId>,
) -> Vec<Candidate<'a>> {
    let Some(member) = member else {
        return ready;
    };
    if let Some(index) = ready.iter().position(|candidate| &candidate.id == member) {
        let candidate = ready.remove(index);
        ready.insert(0, candidate);
    }
    ready
}

fn apply(shared: &Shared, candidate: &Candidate<'_>, verdict: &Verdict, now_ms: u64) {
    {
        let mut states = shared.states();
        states.apply(&candidate.key_id, &candidate.id, verdict, now_ms);
    }
    shared.changed();
}

fn apply_kept(shared: &Shared, kept: &[(&Candidate<'_>, Verdict)], now_ms: u64) {
    if kept.is_empty() {
        return;
    }
    {
        let mut states = shared.states();
        for (candidate, verdict) in kept {
            states.apply(&candidate.key_id, &candidate.id, verdict, now_ms);
        }
    }
    shared.changed();
}

fn apply_finish(shared: &Shared, candidate: &Candidate<'_>, finish: &[Verdict], now_ms: u64) {
    if finish.is_empty() {
        return;
    }
    {
        let mut states = shared.states();
        for verdict in finish {
            states.apply(&candidate.key_id, &candidate.id, verdict, now_ms);
        }
    }
    shared.changed();
}

/// Records `candidate` as the conversation's member (design section 4.2):
/// the member whose answer goes to the harness, from the moment it starts.
fn remember(shared: &Shared, inbound: &Inbound<'_>, candidate: &Candidate<'_>) {
    shared.conversations().record(
        &inbound.group.name,
        &inbound.conversation,
        candidate.id.clone(),
        super::now_ms(),
    );
}

/// What a request did, for the log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Ending {
    PassedOn,
    Stream(StreamEnd),
    GroupOut,
}

/// The word the log line shows for what a request did.
pub(super) fn word(ending: &Ending) -> &'static str {
    match ending {
        Ending::PassedOn => "passed on",
        Ending::Stream(end) => end_word(end),
        Ending::GroupOut => "group out",
    }
}

/// One answer to write to the harness: a whole body, a held stream's bytes,
/// or a refusal made here.
enum Answer {
    Whole {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    Held {
        status: u16,
        headers: Vec<(String, String)>,
        held: Vec<u8>,
    },
    Refusal(Refusal),
}

impl Answer {
    fn status(&self) -> u16 {
        match self {
            Self::Whole { status, .. } | Self::Held { status, .. } => *status,
            Self::Refusal(refusal) => refusal.status,
        }
    }
}

fn write_answer(request: tiny_http::Request, shape: Shape, answer: Answer) {
    match answer {
        Answer::Refusal(refusal) => refuse(request, shape, &refusal),
        Answer::Whole {
            status,
            headers,
            body,
        } => write_whole(request, status, &headers, &body),
        Answer::Held {
            status,
            headers,
            held,
        } => {
            let mut writer = request.into_writer();
            if write_head(&mut writer, status, &headers, None).is_ok()
                && write_chunk(&mut writer, &held).is_ok()
            {
                let _ = end_chunks(&mut writer);
            }
        }
    }
}

/// The answer for a group with no ready member (design section 4.5),
/// touching no upstream.
pub(super) fn group_answer(
    shared: &Shared,
    inbound: &Inbound<'_>,
    keyed: &[Candidate<'_>],
    now_ms: u64,
    request: tiny_http::Request,
) -> u16 {
    let keys: Vec<String> = keyed
        .iter()
        .map(|candidate| candidate.key_id.clone())
        .collect();
    let pairs: Vec<(String, MemberId)> = keyed
        .iter()
        .map(|candidate| (candidate.key_id.clone(), candidate.id.clone()))
        .collect();
    let names: Vec<String> = keyed
        .iter()
        .map(|candidate| candidate.upstream.name.clone())
        .collect();
    let (renews_at, refused) = {
        let states = shared.states();
        (
            states.renews_at(&pairs, now_ms),
            states.all_refused(&keys).then_some(names),
        )
    };
    let out = state::group_out(&inbound.group.name, renews_at, refused.as_deref(), now_ms);
    write_group_out(request, inbound.shape, &out)
}

fn write_group_out(request: tiny_http::Request, shape: Shape, out: &GroupOut) -> u16 {
    let body = reply::error_body(shape, out.status, &out.message);
    let mut response = tiny_http::Response::from_string(body)
        .with_status_code(tiny_http::StatusCode(out.status))
        .with_header(header("content-type", "application/json"));
    if let Some(seconds) = out.retry_after {
        response.add_header(header("retry-after", &seconds.to_string()));
    }
    if out.no_retry {
        response.add_header(header("x-should-retry", "false"));
    }
    let _ = request.respond(response);
    out.status
}

/// The outcome of one member's attempt.
enum Attempt {
    /// The harness has its answer (the relay wrote it when `answer` is none).
    Done {
        status: u16,
        answer: Option<Answer>,
        ending: Ending,
    },
    /// Move on to the next member; `answer` is what to pass on if it comes
    /// to that.
    Failed { verdict: Verdict, answer: Answer },
}

/// Tries the ready members in order and answers the harness (design
/// sections 4.3 and 4.4); gives the log's status, last member and word.
/// `ready` is never empty (serve answers a group with no ready member
/// itself) and the first member is always tried, so a failed run always has
/// a last answer.
pub(super) fn run<'a>(
    shared: &Shared,
    inbound: &Inbound<'_>,
    keyed: &[Candidate<'a>],
    ready: &[Candidate<'a>],
    request: tiny_http::Request,
    started: Instant,
) -> (u16, String, Ending) {
    let mut request = Some(request);
    let deadline = started + shared.limits.first_event;
    let mut kept: Vec<(&Candidate<'a>, Verdict)> = Vec::new();
    let mut pending: Option<(&Candidate<'a>, Tried, Answer)> = None;
    let mut last_upstream = "-".to_string();
    let mut every_starred = true;
    for (index, candidate) in ready.iter().enumerate() {
        if expired(index, deadline, Instant::now()) {
            break;
        }
        log_left_behind(shared, inbound, pending.take());
        last_upstream = candidate.upstream.name.clone();
        let (attempt, tried) = attempt(shared, inbound, candidate, &mut request, &kept);
        match attempt {
            Attempt::Done {
                status,
                answer,
                ending,
            } => {
                // A relayed stream (no answer here) applied the kept
                // verdicts and recorded its member when it started.
                if let Some(answer) = answer {
                    apply_kept(shared, &kept, super::now_ms());
                    remember(shared, inbound, candidate);
                    log_line(shared, inbound, candidate, &tried, answer_word(&answer));
                    let request = request.take().expect("no stream took the request");
                    write_answer(request, inbound.shape, answer);
                } else {
                    log_line(shared, inbound, candidate, &tried, word(&ending));
                }
                return (status, last_upstream, ending);
            }
            Attempt::Failed { verdict, answer } => {
                if verdict.is_starred() {
                    kept.push((candidate, verdict));
                } else {
                    apply(shared, candidate, &verdict, super::now_ms());
                    every_starred = false;
                }
                pending = Some((candidate, tried, answer));
            }
        }
    }
    let now_ms = super::now_ms();
    let (candidate, tried, answer) = pending
        .take()
        .expect("a tried member leaves an attempt to log");
    if every_starred {
        let status = answer.status();
        log_line(shared, inbound, candidate, &tried, answer_word(&answer));
        let request = request.take().expect("no stream took the request");
        write_answer(request, inbound.shape, answer);
        return (status, last_upstream, Ending::PassedOn);
    }
    log_line(shared, inbound, candidate, &tried, "group out");
    apply_kept(shared, &kept, now_ms);
    let request = request.take().expect("no stream took the request");
    let status = group_answer(shared, inbound, keyed, now_ms, request);
    (status, last_upstream, Ending::GroupOut)
}

/// Writes one member's line under the request's group and conversation.
fn log_line(
    shared: &Shared,
    inbound: &Inbound<'_>,
    candidate: &Candidate<'_>,
    tried: &Tried,
    outcome: &str,
) {
    super::log_attempt(shared, inbound, &candidate.upstream.name, tried, outcome);
}

/// Logs a failed attempt whose answer is dropped because another member is
/// now being tried.
fn log_left_behind(
    shared: &Shared,
    inbound: &Inbound<'_>,
    pending: Option<(&Candidate<'_>, Tried, Answer)>,
) {
    if let Some((candidate, tried, _answer)) = pending {
        log_line(shared, inbound, candidate, &tried, "next member");
    }
}

/// The time before the first event is spent, so no further member is tried
/// (design section 4.3). The first member is always tried.
pub(super) fn expired(index: usize, deadline: Instant, now: Instant) -> bool {
    index > 0 && now >= deadline
}

fn attempt(
    shared: &Shared,
    inbound: &Inbound<'_>,
    candidate: &Candidate<'_>,
    request: &mut Option<tiny_http::Request>,
    kept: &[(&Candidate<'_>, Verdict)],
) -> (Attempt, Tried) {
    let at = super::now_ms();
    let started = Instant::now();
    let upstream = &candidate.upstream;
    let response = match send(shared, inbound, &candidate.member, upstream, candidate.key) {
        Ok(response) => response,
        Err(refusal) => {
            let tried = Tried {
                at,
                status: None,
                ms: None,
            };
            let attempt = Attempt::Failed {
                verdict: verdict::of_transport_error(),
                answer: Answer::Refusal(refusal),
            };
            return (attempt, tried);
        }
    };
    let tried = Tried {
        at,
        status: Some(response.status().as_u16()),
        ms: Some(started.elapsed().as_millis() as u64),
    };
    let attempt = answer_for(shared, inbound, candidate, response, at, request, kept);
    (attempt, tried)
}

/// What a member's response means for the request, once its headers are in.
fn answer_for(
    shared: &Shared,
    inbound: &Inbound<'_>,
    candidate: &Candidate<'_>,
    response: ureq::http::Response<ureq::Body>,
    now_ms: u64,
    request: &mut Option<tiny_http::Request>,
    kept: &[(&Candidate<'_>, Verdict)],
) -> Attempt {
    let status = response.status().as_u16();
    let upstream = &candidate.upstream;
    let headers = passed_response_headers(response.headers());
    if !(200..=299).contains(&status) {
        return match read_answer(response, upstream, shared.limits.max_body) {
            Ok(body) => whole_or_failed(body, status, headers, &candidate.member.model, now_ms),
            Err(unread) => unread_answer(unread),
        };
    }
    if !is_event_stream(response.headers()) {
        return match read_answer(response, upstream, shared.limits.max_body) {
            Ok(body) => Attempt::Done {
                status,
                answer: Some(Answer::Whole {
                    status,
                    headers,
                    body,
                }),
                ending: Ending::PassedOn,
            },
            Err(unread) => unread_answer(unread),
        };
    }
    streamed(
        shared,
        candidate,
        response,
        status,
        headers,
        request,
        || {
            apply_kept(shared, kept, super::now_ms());
            remember(shared, inbound, candidate);
        },
    )
}

/// The log word for an answer written to the harness: a refusal the gateway
/// made replaced the member's answer; any other answer went as it came.
fn answer_word(answer: &Answer) -> &'static str {
    match answer {
        Answer::Refusal(_) => "replaced",
        _ => "passed on",
    }
}

/// A non-2xx answer: failed over when its verdict says so, else passed on.
fn whole_or_failed(
    body: Vec<u8>,
    status: u16,
    headers: Vec<(String, String)>,
    model: &str,
    now_ms: u64,
) -> Attempt {
    let verdict = verdict::of_status(status, &headers, &body, model, now_ms);
    let answer = Answer::Whole {
        status,
        headers,
        body,
    };
    if verdict.fails_over() {
        Attempt::Failed { verdict, answer }
    } else {
        Attempt::Done {
            status,
            answer: Some(answer),
            ending: Ending::PassedOn,
        }
    }
}

/// An answer that could not be read whole after its headers: a failed read
/// cools the member and moves on, an answer over the size limit is passed on
/// as a refusal.
fn unread_answer(unread: Unread) -> Attempt {
    match unread {
        Unread::Failed(refusal) => Attempt::Failed {
            verdict: verdict::of_transport_error(),
            answer: Answer::Refusal(refusal),
        },
        Unread::TooLarge(refusal) => Attempt::Done {
            status: refusal.status,
            answer: Some(Answer::Refusal(refusal)),
            ending: Ending::PassedOn,
        },
    }
}

/// A 2xx event stream: hold its first event, fail over on an error there,
/// and otherwise relay it. A relay is this member answering, so when it
/// starts the starred verdicts of the members before it are applied (other
/// requests skip those members while the stream runs) and it becomes the
/// conversation's member.
fn streamed(
    shared: &Shared,
    candidate: &Candidate<'_>,
    response: ureq::http::Response<ureq::Body>,
    status: u16,
    headers: Vec<(String, String)>,
    request: &mut Option<tiny_http::Request>,
    starting: impl FnOnce(),
) -> Attempt {
    let api = candidate.upstream.api;
    let upstream = candidate.upstream.name.clone();
    let mut reader = stream::ThreadedReader::spawn(response.into_body().into_reader());
    let mut watch = stream::StreamWatch::new(
        shared.limits.idle,
        shared.limits.dead_socket,
        Instant::now(),
    );
    let held = match stream::hold_first(&mut reader, api, &mut watch) {
        Held::Ended => {
            return Attempt::Failed {
                verdict: Verdict::Cool {
                    for_ms: Some(SERVER_COOL_MS),
                },
                answer: Answer::Refusal(refusal(
                    502,
                    format!(
                        "onerig-gateway: the stream from {upstream} ended before its first event"
                    ),
                )),
            };
        }
        Held::Event(held) => match failing_first_event(api, &held, &headers) {
            Some(verdict) => {
                return Attempt::Failed {
                    verdict,
                    answer: Answer::Held {
                        status,
                        headers,
                        held,
                    },
                };
            }
            None => held,
        },
        Held::Full(held) => held,
    };
    starting();
    let head = stream::Head {
        status,
        headers: &headers,
        api,
        upstream: &upstream,
    };
    relay_stream(
        shared,
        candidate,
        request,
        &mut reader,
        &mut watch,
        head,
        &held,
    )
}

/// The verdict of a held first event that is an error the request fails
/// over on; `None` for any other first event.
fn failing_first_event(
    api: crate::config::Api,
    held: &[u8],
    headers: &[(String, String)],
) -> Option<Verdict> {
    let kind = stream::held_error(api, held)?;
    let verdict = verdict::of_first_event(&kind, headers, super::now_ms());
    verdict.fails_over().then_some(verdict)
}

fn relay_stream(
    shared: &Shared,
    candidate: &Candidate<'_>,
    request: &mut Option<tiny_http::Request>,
    reader: &mut impl stream::ChunkReader,
    watch: &mut stream::StreamWatch,
    head: stream::Head<'_>,
    held: &[u8],
) -> Attempt {
    let status = head.status;
    let headers = head.headers;
    let request = request.take().expect("a relay takes the request once");
    let end = stream::relay(request, reader, watch, head, held, |end, later_error| {
        let mut finish = Vec::new();
        if matches!(end, StreamEnd::EndedEarly) {
            finish.push(Verdict::Cool {
                for_ms: Some(SERVER_COOL_MS),
            });
        }
        if let Some(kind) = later_error {
            finish.push(verdict::of_first_event(kind, headers, super::now_ms()));
        }
        apply_finish(shared, candidate, &finish, super::now_ms());
    });
    Attempt::Done {
        status,
        answer: None,
        ending: Ending::Stream(end),
    }
}
