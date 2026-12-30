//! The router against the contract, and what every operation gets for free.

mod access;
mod accounts;
mod agents;
mod diagnostics;
mod executions;
mod installs;
mod named_profiles;
mod profiles;
mod projects;
mod secrets;
mod setup;
mod sign_in;
mod sign_ins;
mod workflows;

use super::*;
use crate::{
    adapters::programs::{FindSecret, Folders, Programs, has_command},
    domain::{
        Answer, Diagnosis, Engine, EngineState, Needs, Phase, Refusal, Status, same_revision,
    },
    graph,
    store::{Access, Begun, Database, Secrets, SignInCode, StateFolder},
};
use amaru_contracts::types::{RuntimeCompleteSetup, RuntimeSetup};
use axum::{
    Json,
    body::{Body as Bytes, to_bytes},
    extract::Path,
    http::{HeaderMap, Method, StatusCode},
    middleware::map_request,
    routing::{get, post as posted},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path as FilePath, PathBuf},
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::Notify;
use tower::ServiceExt as _;

/// To check the answers. Compiling them for each would take minutes.
static SCHEMAS: LazyLock<Schemas> = LazyLock::new(|| Schemas::new().unwrap());

const METHODS: [Method; 5] = [
    Method::GET,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
];

fn contract() -> Value {
    serde_yaml::from_str(amaru_contracts::openapi::RUNTIME).unwrap()
}

/// The operations of the contract: method, path and description.
fn operations(contract: &Value) -> Vec<(Method, String, Value)> {
    let paths = contract["paths"].as_object().unwrap();
    let all = paths.iter().flat_map(|(path, methods)| {
        METHODS.iter().filter_map(move |method| {
            let found = methods.get(method.as_str().to_lowercase())?;
            Some((method.clone(), path.clone(), found.clone()))
        })
    });
    all.collect()
}

type Reports = Arc<Mutex<Vec<String>>>;

/// Finds the secrets in `secrets`.
fn finds(secrets: &Secrets) -> FindSecret {
    let secrets = secrets.clone();
    Arc::new(move |name| {
        let secrets = secrets.clone();
        Box::pin(async move { Ok(secrets.value(name).await.unwrap()) })
    })
}

/// Runs programs, with the secrets in `secrets`.
fn programs(folder: &StateFolder, database: &Database, secrets: &Secrets) -> Programs {
    let report = |of: &str, why: &str| unreachable!("{of}: {why}");
    let accounts = Folders::new(folder.path().join("accounts"));
    let find = finds(secrets);
    Programs::new(Arc::new(database.clone()), accounts, find, Arc::new(report))
}

/// A machine where nothing is wrong.
struct Fine;

impl Machine for Fine {
    fn look(&self) -> Answer<'_, Vec<Diagnosis>> {
        let fine = Diagnosis::new("engine", "Container engine", Status::Ok, "podman 5");
        Box::pin(async move { Ok(vec![fine]) })
    }

    fn engine(&self) -> Answer<'_, Engine> {
        let fine = Engine {
            state: EngineState::Ready,
            name: Some("podman"),
            version: "5.8.10".to_owned(),
        };
        Box::pin(async move { Ok(fine) })
    }
}

/// GitHub knows Runtime, and nothing asks for more.
impl Forge for Fine {
    fn signed_in(&self) -> Answer<'_, Diagnosis> {
        let fine = Diagnosis::new("forge", "Forge access", Status::Ok, "signed in");
        Box::pin(async move { Ok(fine) })
    }

    fn reach<'a>(&'a self, needs: &'a Needs) -> Answer<'a, Vec<Diagnosis>> {
        unreachable!("{needs:?}")
    }
}

fn health() -> Health {
    Health {
        phase: Phase::Ok,
        started_at: chrono::DateTime::UNIX_EPOCH,
        uptime: Duration::from_secs(5),
    }
}

fn forge(gh: Option<&FilePath>, secrets: &Secrets) -> Arc<dyn Forge> {
    match gh {
        Some(gh) => Arc::new(access::forges(gh, finds(secrets))),
        None => Arc::new(Fine),
    }
}

fn writes_to(reports: &Reports) -> Reporter {
    let seen = Arc::clone(reports);
    Arc::new(move |operation, error| {
        seen.lock().unwrap().push(format!("{operation}: {error}"));
    })
}

/// Only the command `claude` is on the path of this machine.
fn is_there(command: &str, path: Option<&str>) -> bool {
    path.map_or(command == "claude", |path| has_command(command, Some(path)))
}

/// An API with its reports.
fn api(
    access: &Access,
    folder: &StateFolder,
    database: &Database,
    secrets: Secrets,
    gh: Option<&FilePath>,
) -> (Arc<Api>, Reports) {
    let reports = Reports::default();
    let api = Api {
        schemas: Schemas::new().unwrap(),
        health: Arc::new(health),
        report: writes_to(&reports),
        operators: Arc::new(access.clone()),
        operations: Arc::new(programs(folder, database, &secrets)),
        forge: forge(gh, &secrets),
        secrets: Arc::new(secrets),
        projects: Arc::new(database.clone()),
        workflows: Arc::new(database.clone()),
        resources: Arc::new(database.clone()),
        roles: Arc::new(database.clone()),
        drivers: Arc::new(database.clone()),
        accounts: Arc::new(database.clone()),
        profiles: Arc::new(database.clone()),
        executions: Arc::new(database.clone()),
        has_command: Arc::new(is_there),
        machine: Arc::new(Fine),
        answers: Arc::new(database.clone()),
        checked: Checked::default(),
        setup: Arc::new(database.clone()),
        stopped: Arc::new(|| Box::pin(std::future::pending())),
        names: vec!["amaru.example.org".into()],
        tries: Tries::default(),
        changes: Changes::default(),
    };
    (Arc::new(api), reports)
}

/// The credentials that a request has.
#[derive(Clone)]
enum As {
    Browser { cookie: String, csrf: String },
    Script(String),
}

impl As {
    /// Sign in, past the API.
    async fn operator(access: &Access, code: &SignInCode) -> Self {
        let code = code.create().unwrap().0;
        let new = access.sign_in(&code).await.unwrap().unwrap();
        Self::Browser {
            cookie: format!("theme=dark; {}={}", gate::COOKIE, new.value),
            csrf: new.of.csrf,
        }
    }

    fn sends(&self, mut request: Request) -> Request {
        let headers = request.headers_mut();
        match self {
            Self::Browser { cookie, csrf } => {
                headers.insert("Cookie", cookie.parse().unwrap());
                headers.insert("X-Amaru-CSRF", csrf.parse().unwrap());
            }
            Self::Script(token) => {
                let value = format!("Bearer {token}").parse().unwrap();
                headers.insert("Authorization", value);
            }
        }
        request
    }
}

fn request(method: &Method, path: &str, body: &str) -> Request {
    let request = axum::http::Request::builder().method(method).uri(path);
    let request = request.header("Host", "localhost:8775");
    let request = request.header("Content-Type", "application/json; charset=utf-8");
    request.body(Bytes::from(body.to_owned())).unwrap()
}

fn read(path: &str) -> Request {
    request(&Method::GET, path, "")
}

fn put(path: &str, body: &Value) -> Request {
    request(&Method::PUT, path, &body.to_string())
}

fn post(path: &str, body: &Value) -> Request {
    request(&Method::POST, path, &body.to_string())
}

/// The problems of a refused request.
async fn problems(router: &Router, id: &str, request: Request) -> Value {
    let (status, _, answer) = ask(router, id, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    answer["error"]["details"]["problems"].clone()
}

async fn send(router: &Router, request: Request) -> (StatusCode, Value) {
    let (status, _, answer) = send_whole(router, request).await;
    (status, answer)
}

async fn send_whole(router: &Router, request: Request) -> (StatusCode, HeaderMap, Value) {
    let answer = router.clone().oneshot(request).await.unwrap();
    let (head, body) = answer.into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap();
    let body = match body.is_empty() {
        true => Value::Null,
        false => serde_json::from_slice(&body).unwrap(),
    };
    (head.status, head.headers, body)
}

/// The code of an error, which has to follow the contract.
fn code(answer: &Value) -> &str {
    let problems = SCHEMAS.check("Error.json", answer).unwrap();
    assert!(problems.is_empty(), "{problems:?} in {answer}");
    answer["error"]["code"].as_str().unwrap()
}

/// Send it, and check the answer against what the contract has for `id`.
async fn ask(router: &Router, id: &str, request: Request) -> (StatusCode, HeaderMap, Value) {
    let (status, headers, answer) = send_whole(router, request).await;
    let contract = contract();
    let all = operations(&contract);
    let (_, _, found) = all.iter().find(|o| o.2["operationId"] == id).unwrap();
    let expected = &found["responses"][status.as_str()];
    if expected.is_null() {
        code(&answer);
        return (status, headers, answer);
    }
    let schema = &expected["content"]["application/json"]["schema"]["$ref"];
    match schema.as_str() {
        None => assert_eq!(answer, Value::Null, "{id}"),
        Some(schema) => {
            let schema = schema.strip_prefix("../schemas/").unwrap();
            let problems = SCHEMAS.check(schema, &answer).unwrap();
            assert!(problems.is_empty(), "{id}: {problems:?} in {answer}");
        }
    }
    (status, headers, answer)
}

#[test]
fn every_operation_is_served_or_listed_as_not_built() {
    let contract = contract();
    let all = operations(&contract);
    // Also `head`, `options` and `trace` would be operations.
    let text = amaru_contracts::openapi::RUNTIME;
    assert_eq!(all.len(), text.matches(" operationId: ").count());
    let all: BTreeSet<_> = all
        .iter()
        .map(|o| o.2["operationId"].as_str().unwrap())
        .collect();

    let list = include_str!("not-built.txt");
    let list = list.lines().filter(|line| !line.starts_with('#'));
    let listed: BTreeSet<&str> = list.flat_map(str::split_whitespace).collect();
    let served: BTreeSet<&str> = operations::all().iter().map(|o| o.id).collect();
    let both: Vec<_> = served.intersection(&listed).collect();
    assert!(both.is_empty(), "served, so take it off the list: {both:?}");
    let known: BTreeSet<&str> = served.union(&listed).copied().collect();
    let differ: Vec<_> = known.symmetric_difference(&all).collect();
    assert!(differ.is_empty(), "the contract differs in {differ:?}");
}

/// Each method on each path of the contract: only what the table names is
/// there, and it is what the contract has there.
#[tokio::test]
async fn the_router_has_the_paths_and_methods_of_the_contract() {
    let contract = contract();
    let all = operations(&contract);
    let served: Vec<_> = operations::all().iter().map(|o| o.id).collect();
    let fixture = Fixture::new();
    let Started { router, access, .. } = fixture.real().await;
    // Not the session, which `signOut` ends.
    let token = access.create_token("all", None).await.unwrap();
    let script = As::Script(token.value);
    let paths: BTreeSet<&String> = all.iter().map(|o| &o.1).collect();
    let mut found = 0;
    for path in paths {
        for method in &METHODS {
            let here = all.iter().find(|o| o.0 == *method && o.1 == *path);
            let id = here.map(|o| o.2["operationId"].as_str().unwrap());
            let expected = id.is_some_and(|id| served.contains(&id));
            let real = format!("/v1{}", path.replace(['{', '}'], ""));
            let asked = script.sends(request(method, &real, "{}"));
            let (status, answer) = send(&router, asked).await;
            // Not a record that is not there.
            let missing = answer.to_string().contains("does not serve");
            if expected {
                assert!(!missing, "{method} {path}");
                found += 1;
            } else {
                assert!(missing, "{method} {path}: {status}");
                assert_eq!(code(&answer), "not_found");
            }
        }
    }
    assert_eq!(found, served.len());
}

#[test]
fn only_what_the_contract_opens_is_open_to_anyone() {
    let contract = contract();
    let all = operations(&contract);
    for served in operations::all() {
        let (_, _, found) = all
            .iter()
            .find(|o| o.2["operationId"] == served.id)
            .unwrap();
        assert_eq!(found["security"] == json!([]), served.open, "{}", served.id);
    }
}

#[tokio::test]
async fn an_answer_follows_the_contract() {
    let contract = contract();
    let fixture = Fixture::new();
    let router = fixture.real().await.router;
    let (status, answer) = send(&router, request(&Method::GET, "/v1/health", "")).await;
    assert_eq!(status, StatusCode::OK);
    let content = &contract["paths"]["/health"]["get"]["responses"]["200"]["content"];
    let schema = content["application/json"]["schema"]["$ref"]
        .as_str()
        .unwrap();
    let schema = schema.strip_prefix("../schemas/").unwrap();
    let problems = SCHEMAS.check(schema, &answer).unwrap();
    assert!(problems.is_empty(), "{problems:?} in {answer}");
    assert_eq!(
        (&answer["status"], &answer["uptimeSeconds"]),
        (&json!("ok"), &json!(5))
    );
}

#[test]
fn a_code_has_the_status_of_the_contract() {
    let contract = contract();
    let text = contract["components"]["responses"]["Error"]["description"]
        .as_str()
        .unwrap();
    let words: Vec<&str> = text
        .split([' ', ',', '.', '\n'])
        .filter(|w| !w.is_empty())
        .collect();
    let mut seen = 0;
    for (i, word) in words.iter().enumerate() {
        let Ok(code) = word.parse() else { continue };
        // The next number is its status: `forbidden and forbidden_origin 403`.
        let status = words[i..]
            .iter()
            .find_map(|w| w.parse::<u16>().ok())
            .unwrap();
        assert_eq!(answer::status(code), status, "{word}");
        seen += 1;
    }
    assert_eq!(seen, 9);
}

#[test]
fn a_page_has_the_limits_of_the_contract() {
    let limit = &contract()["components"]["parameters"]["limit"]["schema"];
    assert_eq!(limit["default"], Page::DEFAULT);
    assert_eq!(
        (&limit["minimum"], &limit["maximum"]),
        (&json!(1), &json!(Page::MAX))
    );
}

/// A command that needs the database: it counts in `done` how often it ran.
async fn completed(
    database: Database,
    done: Arc<Mutex<u32>>,
    body: Body<RuntimeCompleteSetup>,
) -> Result<Response, Failure> {
    let work = match database.begin(body.command("completeSetup")?).await? {
        Begun::Again(answer) => return Ok(stored(StatusCode::OK, answer)),
        Begun::First(work) => work,
    };
    let times = {
        let mut done = done.lock().unwrap();
        *done += 1;
        *done
    };
    let answer = json!({"needed": false, "problems": [format!("time {times}")]});
    let answer: RuntimeSetup = serde_json::from_value(answer).unwrap();
    let answer = serde_json::to_string(&answer).unwrap();
    Ok(stored(StatusCode::OK, work.finish(answer).await?))
}

async fn list(page: Page) -> Json<Value> {
    let names = ["a", "b", "d", "e", "ç"].into_iter();
    let after = page.after.clone();
    let rest = names.filter(|n| after.as_ref().is_none_or(|after| *n > after.as_str()));
    let (items, next) = page.cut(rest.take(page.look_up()).collect(), |n| *n);
    Json(json!({ "items": items, "nextCursor": next }))
}

async fn delete(Revision(expected): Revision) -> Result<Json<Value>, Failure> {
    same_revision(expected, 7)?;
    Ok(Json(json!({})))
}

/// The signals of a change that fails when it is told to.
#[derive(Default)]
struct Slow {
    started: Notify,
    end: Notify,
}

impl Slow {
    async fn run(self: Arc<Self>) -> Failure {
        self.started.notify_one();
        self.end.notified().await;
        Refusal::Failed("it was too slow".into()).into()
    }
}

async fn fail(Path(secret): Path<String>) -> Failure {
    Refusal::Failed(format!("the disk has no {secret}").into()).into()
}

/// Operations that are not in the table, to try what each gets.
fn examples(database: &Database, fixture: &Fixture) -> Vec<Operation> {
    let (database, done) = (database.clone(), Arc::clone(&fixture.done));
    let slow = Arc::clone(&fixture.slow);
    let complete = move |body| completed(database, done, body);
    let of = |id, path, handler| Operation {
        id,
        path,
        open: false,
        handler,
    };
    vec![
        of("complete", "/complete", posted(complete.clone())),
        of("completeOne", "/complete/{id}", posted(complete)),
        of("list", "/list", get(list)),
        of("delete", "/delete", axum::routing::delete(delete)),
        of("record", "/record/{id}", get(async |Id(id)| Json(id))),
        of("slow", "/slow", posted(move || slow.run())),
        of("fail", "/fail/{secret}", get(fail)),
    ]
}

/// `request` is refused as one that the contract does not allow, for `problem`.
async fn is_invalid(router: &Router, request: Request, problem: &str) {
    let (status, answer) = send(router, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert_eq!(code(&answer), "invalid_request");
    assert_eq!(answer["error"]["details"]["problems"], json!([problem]));
}

struct Fixture {
    folder: tempfile::TempDir,
    /// The stand-in for `gh`. Without one, nothing asks GitHub.
    gh: Option<PathBuf>,
    done: Arc<Mutex<u32>>,
    slow: Arc<Slow>,
}

/// A started API.
struct Started {
    /// Sends what has no credentials of its own as the operator, in a browser.
    router: Router,
    /// Sends requests as they are.
    bare: Router,
    access: Access,
    code: SignInCode,
    reports: Reports,
    changes: Changes,
    database: Database,
    folder: StateFolder,
}

/// Take the state folder, which the start before may have just let go of.
/// The lock can outlive it for a moment: a child process that another test
/// forks then holds a copy of the lock's file until it runs its program, and
/// a machine that checks each program it starts makes that moment long.
async fn take_folder(path: &FilePath) -> StateFolder {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let opened = StateFolder::open(path);
        if opened.is_ok() || std::time::Instant::now() >= deadline {
            return opened.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl Fixture {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        Self {
            folder,
            gh: None,
            done: Arc::default(),
            slow: Arc::default(),
        }
    }

    /// Start the example operations with what the last start left.
    async fn start(&self) -> Started {
        self.with(|database| examples(database, self)).await
    }

    /// Start the operations of the contract.
    async fn real(&self) -> Started {
        self.with(|_| operations::all()).await
    }

    async fn with(&self, operations: impl FnOnce(&Database) -> Vec<Operation>) -> Started {
        let folder = take_folder(&self.folder.path().join("state")).await;
        let database = Database::sqlite(&folder).await.unwrap();
        let code = SignInCode::new(folder.path());
        let access = Access::new(database.clone(), code.clone());
        let key = folder.path().join("secret.key");
        let secrets = Secrets::open(&database, &key).await.unwrap();
        let built_in = graph::built_in().unwrap();
        Box::pin(database.bring_built_in(&built_in)).await.unwrap();
        let (api, reports) = api(&access, &folder, &database, secrets, self.gh.as_deref());
        let changes = api.changes.clone();
        let bare = serve(api, operations(&database));
        let operator = As::operator(&access, &code).await;
        let router = signed_in_as(operator, bare.clone());
        Started {
            router,
            bare,
            access,
            code,
            reports,
            changes,
            database,
            folder,
        }
    }
}

/// `router` for requests that `operator` sends, but for those with a token.
fn signed_in_as(operator: As, router: Router) -> Router {
    router.layer(map_request(move |request: Request| {
        let given = request.headers().contains_key("Authorization");
        let request = if given {
            request
        } else {
            operator.sends(request)
        };
        std::future::ready(request)
    }))
}

fn complete(key: &str, outcome: &str) -> String {
    json!({"idempotencyKey": key, "outcome": outcome}).to_string()
}

#[tokio::test]
async fn a_key_gives_its_first_answer_after_a_restart_too() {
    let fixture = Fixture::new();
    let Started {
        router,
        database,
        folder,
        bare,
        ..
    } = fixture.start().await;
    let ask = |body: &str| request(&Method::POST, "/v1/complete", body);
    let (status, first) = send(&router, ask(&complete("k", "finished"))).await;
    assert_eq!(
        (status, &first["problems"][0]),
        (StatusCode::OK, &json!("time 1"))
    );
    database.close().await;
    drop((router, bare, folder));

    // Another session is the same operator.
    let Started { router, access, .. } = fixture.start().await;
    // The same request, written in another way.
    let again = "{ \"outcome\": \"finished\",\n \"idempotencyKey\": \"k\" }";
    assert_eq!(send(&router, ask(again)).await, (StatusCode::OK, first));

    let (status, answer) = send(&router, ask(&complete("k", "skipped"))).await;
    assert_eq!((status, code(&answer)), (StatusCode::CONFLICT, "conflict"));
    // Of another record, it is another request too.
    let one = request(&Method::POST, "/v1/complete/1", &complete("k", "finished"));
    assert_eq!(send(&router, one).await.0, StatusCode::CONFLICT);
    // A script does not get what the operator was answered.
    let script = As::Script(access.create_token("s", None).await.unwrap().value);
    let script = script.sends(ask(&complete("k", "finished")));
    assert_eq!(send(&router, script).await.0, StatusCode::CONFLICT);
    assert_eq!(*fixture.done.lock().unwrap(), 1);

    let (_, other) = send(&router, ask(&complete("l", "finished"))).await;
    assert_eq!(other["problems"][0], "time 2");
}

#[tokio::test]
async fn a_body_that_the_contract_does_not_allow_does_nothing() {
    let fixture = Fixture::new();
    let router = fixture.start().await.router;
    let later = complete("k", "later");
    let more = r#"{"idempotencyKey": "k", "outcome": "finished", "a": 1}"#;
    let long = complete(&"k".repeat(201), "finished");
    let large = complete(&"k".repeat(4 * 1024 * 1024), "finished");
    for (body, problem) in [
        ("{", "malformed"),
        (r#"{"outcome": "finished"}"#, "required@/"),
        (&later, "enum@/outcome"),
        (more, "additionalProperties@/"),
        (&long, "maxLength@/idempotencyKey"),
        (&large, "maxLength@/"),
    ] {
        is_invalid(
            &router,
            request(&Method::POST, "/v1/complete", body),
            problem,
        )
        .await;
    }
    let mut plain = request(&Method::POST, "/v1/complete", &complete("k", "finished"));
    let kind = "text/plain".parse().unwrap();
    plain.headers_mut().insert("Content-Type", kind);
    is_invalid(&router, plain, "type@/").await;
    assert_eq!(*fixture.done.lock().unwrap(), 0);
}

#[tokio::test]
async fn a_list_comes_in_pages() {
    let fixture = Fixture::new();
    let router = fixture.start().await.router;
    let ask = |query: &str| request(&Method::GET, &format!("/v1/list?{query}"), "");
    let mut query = "limit=2".to_owned();
    let mut pages = Vec::new();
    loop {
        let answer = send(&router, ask(&query)).await.1;
        pages.push(answer["items"].clone());
        let Some(next) = answer["nextCursor"].as_str() else {
            break;
        };
        query = format!("limit=2&cursor={next}");
    }
    assert_eq!(pages, [json!(["a", "b"]), json!(["d", "e"]), json!(["ç"])]);

    // A page that is just full is the last one.
    let all = send(&router, ask("limit=5")).await.1;
    assert_eq!(all["nextCursor"], Value::Null);
}

#[tokio::test]
async fn a_page_that_the_contract_does_not_allow_is_refused() {
    let fixture = Fixture::new();
    let router = fixture.start().await.router;
    for (query, problem) in [
        ("limit=0", "limit"),
        ("limit=201", "limit"),
        ("limit=x", "limit"),
        ("cursor=%21", "cursor"),
        ("cursor=_w", "cursor"),
        ("cursor=AA", "cursor"),
    ] {
        let path = format!("/v1/list?{query}");
        is_invalid(&router, request(&Method::GET, &path, ""), problem).await;
    }
}

#[tokio::test]
async fn an_old_revision_is_a_conflict() {
    let fixture = Fixture::new();
    let router = fixture.start().await.router;
    let delete = |query: &str| request(&Method::DELETE, &format!("/v1/delete{query}"), "");
    assert_eq!(
        send(&router, delete("?expectedRevision=7")).await.0,
        StatusCode::OK
    );
    let (status, answer) = send(&router, delete("?expectedRevision=6")).await;
    assert_eq!((status, code(&answer)), (StatusCode::CONFLICT, "conflict"));
    assert_eq!(answer["error"]["details"]["currentRevision"], 7);
    for query in ["", "?expectedRevision=0", "?expectedRevision=x"] {
        assert_eq!(
            send(&router, delete(query)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
}

/// The database is not asked: PostgreSQL would fail on the first.
#[tokio::test]
async fn an_id_that_no_record_can_have_is_not_found() {
    let fixture = Fixture::new();
    let router = fixture.start().await.router;
    let get = |id| request(&Method::GET, &format!("/v1/record/{id}"), "");
    for id in ["%00", "%FF", "g"] {
        let (status, answer) = send(&router, get(id)).await;
        let expected = (StatusCode::NOT_FOUND, "not_found");
        assert_eq!((status, code(&answer)), expected, "{id}");
    }
    assert_eq!(send(&router, get("0af")).await.1, "0af");
}

#[tokio::test]
async fn a_failure_inside_is_reported_and_not_told() {
    let fixture = Fixture::new();
    let Started {
        router, reports, ..
    } = fixture.start().await;
    let (status, answer) = send(&router, request(&Method::GET, "/v1/fail/room", "")).await;
    assert_eq!(
        (status, code(&answer)),
        (StatusCode::INTERNAL_SERVER_ERROR, "internal")
    );
    assert!(!answer.to_string().contains("room"), "{answer}");
    assert_eq!(*reports.lock().unwrap(), ["fail: the disk has no room"]);
}

/// The stop waits for it before the database closes, and the log has why it
/// failed.
#[tokio::test]
async fn a_change_goes_on_when_its_caller_hangs_up() {
    let fixture = Fixture::new();
    let started = fixture.start().await;
    let slow = Arc::clone(&fixture.slow);
    let asked = request(&Method::POST, "/v1/slow", "");
    tokio::select! {
        _ = send(&started.router, asked) => panic!("it ended without its signal"),
        () = slow.started.notified() => {}
    }
    assert_eq!(started.access.records().await.len(), 1, "only the sign-in");
    let mut finish = std::pin::pin!(started.changes.finish());
    let early = tokio::time::timeout(Duration::ZERO, &mut finish).await;
    assert!(early.is_err(), "nothing waits for it");
    slow.end.notify_one();
    finish.await;
    let last = started.access.records().await.pop().unwrap();
    assert_eq!((last.1.as_str(), last.3), ("slow", 500));
    assert_eq!(*started.reports.lock().unwrap(), ["slow: it was too slow"]);
}
