//! The normalized-query part of ADR 0015's property test ("The property
//! test: two sessions with different variables never share an entry",
//! point 5), offline and from a fixed seed.
//!
//! The metadata is the variables workload's (#79): two roles, `artist` and
//! `genre`, whose permissions read session variables, on the Chinook models.
//! The requests are that workload's five queries, with variable values drawn
//! from its fixed sets and a fresh value now and then.
//!
//! Each case runs two sessions through one empty cache with the frontend's
//! own parse and normalize (`parse_and_normalize`) and checks that:
//!
//! - every cached operation equals the uncached one for the same session;
//! - two roles never share an entry: two entries, two different operations;
//! - two sessions of the same role with different session variables share
//!   one entry, because normalization reads only the role (asserted, so the
//!   ADR's claim is checked and not assumed);
//! - the first session again is a hit on its own entry.
//!
//! So that a key without the role could not pass unnoticed, the test also
//! requires that the corpus has cases where the two roles' uncached
//! operations differ, and cases where only the variable values differ and
//! the operations differ too.
//!
//! ADR 0019's test 4 runs the same cases by id (`ids_share_an_entry_only_within_a_role`):
//! every id-form entry equals the uncached operation, two roles never share one, and a
//! request sent by id alone after another role registered the text gets its own role's
//! operation. A key without the role would fail the cases where the role changes the
//! operation, which the corpus is again required to have.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use authn_core::{Identity, Role, Session, SessionVariableName, SessionVariableValue};
use graphql_frontend::{
    NormalizedRequest, PersistedQueryNotFound, parse_and_normalize, parse_and_normalize_request,
};
use graphql_schema::GDS;
use lang_graphql::ast::common::Name;
use lang_graphql::http::RawRequest;
use lang_graphql::normalized_ast::Operation;
use lang_graphql::schema::Schema;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use serde_json::{Value, json};
use tier1_cache::persisted::{Digest, Persisted};
use tier1_cache::{CachedOperation, NormalizedKey, Tier1Caches};

const SEED: u64 = 85;
const CASES: usize = 10_000;

const ARTIST_IDS: [i64; 8] = [1, 2, 8, 22, 50, 58, 90, 150];

struct Fixture {
    schema: Arc<Schema<GDS>>,
    flags: metadata_resolve::flags::RuntimeFlags,
}

/// The variables workload's metadata, composed as the latency harness
/// composes it: the subgraphs of its file and of the connector link.
fn fixture() -> Fixture {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let read = |path: &str| -> Value {
        let text = std::fs::read_to_string(root.join(path))
            .unwrap_or_else(|e| panic!("could not read {path}: {e}"));
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("could not parse {path}: {e}"))
    };
    let workload = read("latency-harness/workloads/variables/metadata.json");
    let connector =
        read("engine/tests/execute/common_metadata/postgres_connector_ndc_v01_schema.json");
    let mut subgraphs = workload["subgraphs"].as_array().unwrap().clone();
    subgraphs.extend(connector["subgraphs"].as_array().unwrap().iter().cloned());
    let mut metadata = json!({ "version": workload["version"], "subgraphs": subgraphs });
    if let Some(flags) = workload.get("flags") {
        metadata["flags"] = flags.clone();
    }

    let metadata = open_dds::traits::OpenDd::deserialize(metadata, jsonpath::JSONPath::new())
        .expect("the metadata deserializes");
    let (metadata, _warnings) = metadata_resolve::resolve(
        metadata,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("the metadata resolves");
    let flags = metadata.runtime_flags.clone();
    let schema = GDS {
        metadata: Arc::new(metadata),
    }
    .build_schema()
    .expect("the schema builds");
    Fixture {
        schema: Arc::new(schema),
        flags,
    }
}

#[test]
fn empty_caches_release_each_schema() {
    for _ in 0..32 {
        let schema = fixture().schema;
        let retired = Arc::downgrade(&schema);
        let caches = Tier1Caches::for_schema(&schema);
        assert_eq!(caches.is_some(), !cfg!(feature = "off"));
        drop(schema);
        drop(caches);
        assert!(
            retired.upgrade().is_none(),
            "empty cache retained its schema"
        );
    }
}

#[test]
fn hits_outlive_populated_caches_and_release_their_schema() {
    let s = session("artist", &[("x-mokeql-artist-id", "1")]);
    let mut rng = StdRng::seed_from_u64(SEED);
    for _ in 0..16 {
        let request = request(&mut rng);
        let fixture = fixture();
        let retired = Arc::downgrade(&fixture.schema);
        let caches = fixture.caches();
        let text = fixture.cached(&caches, &s, &request);
        let id = fixture.by_id(&caches, &s, &request, true).unwrap();
        assert!(Arc::ptr_eq(&text, &fixture.cached(&caches, &s, &request)));
        assert!(Arc::ptr_eq(
            &id,
            &fixture.by_id(&caches, &s, &request, false).unwrap()
        ));
        drop(caches);
        drop(fixture);
        assert!(retired.upgrade().is_some());
        assert_eq!(text.operation(), id.operation());
        drop(text);
        assert!(retired.upgrade().is_some());
        drop(id);
        assert!(
            retired.upgrade().is_none(),
            "populated cache retained its schema"
        );
    }
}

fn album_request() -> RawRequest {
    RawRequest {
        operation_name: Some(Name::new("AlbumById").unwrap()),
        query: "query AlbumById($id: Int!) { AlbumByID(AlbumId: $id) { Title } }".to_owned(),
        variables: Some(serde_json::from_value(json!({ "id": 1 })).unwrap()),
    }
}

#[cfg(feature = "off")]
#[test]
fn off_runs_the_text_without_registering_the_id() {
    let fixture = fixture();
    let caches = Tier1Caches::for_schema(&fixture.schema);
    let s = session("artist", &[("x-mokeql-artist-id", "1")]);
    let mut request = album_request();
    let digest = Digest::of(&request.query);
    let run = |request: &RawRequest, registers| {
        parse_and_normalize_request(
            caches.as_ref(),
            &fixture.schema,
            &s,
            request,
            Some(Persisted { digest, registers }),
            &fixture.flags,
        )
        .unwrap()
    };
    let result = run(&request, true).unwrap();
    assert!(matches!(result, NormalizedRequest::Uncached(_)));
    assert_eq!(result.operation(), &fixture.uncached(&s, &request));
    request.query.clear();
    assert!(matches!(run(&request, false), Err(PersistedQueryNotFound)));
}

#[test]
fn a_new_schema_revalidates_the_same_text_and_persisted_id() {
    let s = session("artist", &[("x-mokeql-artist-id", "1")]);
    let request = album_request();
    let old = fixture();
    let caches = old.caches();
    let text = old.cached(&caches, &s, &request);
    let id = old.by_id(&caches, &s, &request, true).unwrap();

    let mut new = fixture();
    let schema = Arc::get_mut(&mut new.schema).unwrap();
    let Some(lang_graphql::schema::TypeInfo::Object(root)) =
        schema.types.get_mut(&schema.query_type)
    else {
        panic!("expected a query root");
    };
    root.fields
        .remove(&Name::new("AlbumByID").unwrap())
        .unwrap();
    let retired = Arc::downgrade(&new.schema);
    let fresh = new.caches();
    assert_eq!(
        new.by_id(&fresh, &s, &request, false).err(),
        Some(PersistedQueryNotFound)
    );
    let registration = Persisted {
        digest: Digest::of(&request.query),
        registers: true,
    };
    for persisted in [None, Some(registration)] {
        assert!(matches!(
            parse_and_normalize_request(
                Some(&fresh),
                &new.schema,
                &s,
                &request,
                persisted,
                &new.flags
            ),
            Err(graphql_frontend::RequestError::ValidationFailed(_))
        ));
    }
    fresh.run_pending_tasks();
    assert_eq!(fresh.normalized_size().entries, 0);
    assert_eq!(fresh.persisted_size().entries, 0);
    drop(fresh);
    drop(new);
    assert!(retired.upgrade().is_none(), "validation retained a schema");
    assert!(Arc::ptr_eq(&text, &old.cached(&caches, &s, &request)));
    assert!(Arc::ptr_eq(
        &id,
        &old.by_id(&caches, &s, &request, false).unwrap()
    ));
}

/// A session of `role` with these session variables, as authentication
/// builds one (the role session variable included).
fn session(role: &str, variables: &[(&str, &str)]) -> Session {
    let variables: BTreeMap<SessionVariableName, SessionVariableValue> = variables
        .iter()
        .map(|(name, value)| {
            (
                SessionVariableName::from_str(name).unwrap(),
                SessionVariableValue::new(value),
            )
        })
        .collect();
    Identity::admin(Role::new("admin"))
        .get_role_authorization(Some(&Role::new(role)))
        .expect("the role is allowed")
        .build_session(variables)
}

fn artist(rng: &mut StdRng) -> Session {
    let i = rng.random_range(0..ARTIST_IDS.len());
    session(
        "artist",
        &[
            ("x-mokeql-user-id", &format!("artist-{}", i + 1)),
            ("x-mokeql-artist-id", &ARTIST_IDS[i].to_string()),
        ],
    )
}

fn genre(rng: &mut StdRng) -> Session {
    let i = rng.random_range(1..=8);
    session(
        "genre",
        &[
            ("x-mokeql-user-id", &format!("genre-{i}")),
            ("x-mokeql-genre-id", &i.to_string()),
        ],
    )
}

fn one_of(rng: &mut StdRng, values: &[i64]) -> Value {
    json!(values[rng.random_range(0..values.len())])
}

/// One of the variables workload's requests, with drawn values. Some go
/// without their operation name, which names the same operation.
fn request(rng: &mut StdRng) -> RawRequest {
    let ten: Vec<i64> = (1..=10).collect();
    let (name, query, variables) = match rng.random_range(0..5) {
        0 => (
            "AlbumById",
            "query AlbumById($albumId: Int!) { AlbumByID(AlbumId: $albumId) { AlbumId Title } }",
            json!({ "albumId": one_of(rng, &ten) }),
        ),
        1 => {
            let limit = if rng.random_range(0..10) == 0 {
                json!(rng.random_range(1000..1_000_000))
            } else {
                json!(100)
            };
            (
                "TracksByAlbum",
                "query TracksByAlbum($albumId: Int!, $limit: Int!) { Track(where: {AlbumId: {_eq_opendd: $albumId}}, limit: $limit) { TrackId_opendd Name Genre { Name } } }",
                json!({ "albumId": one_of(rng, &ten), "limit": limit }),
            )
        }
        2 => (
            "AlbumsArtist",
            "query AlbumsArtist($limit: Int!) { Album(limit: $limit, order_by: {AlbumId: Asc}) { AlbumId Title Artist { ArtistId Name } } }",
            json!({ "limit": one_of(rng, &[10, 20, 30, 40, 50]) }),
        ),
        3 => (
            "TracksByGenre",
            "query TracksByGenre($genreId: Int!) { Track(where: {GenreId: {_eq_opendd: $genreId}}, limit: 50, order_by: {TrackId_opendd: Asc}) { TrackId_opendd Name AlbumId } }",
            json!({ "genreId": one_of(rng, &ten) }),
        ),
        _ => (
            "ArtistAlbumsTracks",
            "query ArtistAlbumsTracks($artistId: Int!) { ArtistByID(ArtistId: $artistId) { ArtistId Name Albums { AlbumId Title Tracks { TrackId_opendd Name } } } }",
            json!({ "artistId": one_of(rng, &[1, 2, 8, 22, 50, 58, 90, 150, 100, 200]) }),
        ),
    };
    RawRequest {
        operation_name: rng.random_bool(0.8).then(|| Name::new(name).unwrap()),
        query: query.to_string(),
        variables: Some(serde_json::from_value(variables).unwrap()),
    }
}

impl Fixture {
    fn caches(&self) -> Tier1Caches {
        if cfg!(feature = "off") {
            // Exercise cache semantics even in the benchmark's off build.
            Tier1Caches::new(Arc::clone(&self.schema))
        } else {
            Tier1Caches::for_schema(&self.schema).expect("caching is enabled")
        }
    }

    fn cached(
        &self,
        caches: &Tier1Caches,
        session: &Session,
        request: &RawRequest,
    ) -> CachedOperation {
        match parse_and_normalize(Some(caches), &self.schema, session, request, &self.flags) {
            Ok(NormalizedRequest::Cached(operation)) => operation,
            Ok(NormalizedRequest::Uncached(_)) => panic!("caches were given"),
            Err(e) => panic!("{} failed with caches: {e}", request.query),
        }
    }

    fn uncached(&self, session: &Session, request: &RawRequest) -> Operation<'_, GDS> {
        match parse_and_normalize(None, &self.schema, session, request, &self.flags) {
            Ok(NormalizedRequest::Uncached(operation)) => operation,
            Ok(NormalizedRequest::Cached(_)) => panic!("no caches were given"),
            Err(e) => panic!("{} failed: {e}", request.query),
        }
    }
}

fn key(session: &Session, request: &RawRequest) -> NormalizedKey {
    NormalizedKey::new(
        session.role.0.as_str(),
        request.operation_name.as_ref().map(Name::as_str),
        &request.query,
        request.variables.as_ref(),
    )
    .expect("a key")
}

#[test]
fn sessions_share_a_normalized_entry_only_within_a_role() {
    let fixture = fixture();
    let mut rng = StdRng::seed_from_u64(SEED);
    let mut different_roles = 0;
    let mut roles_change_the_operation = 0;
    let mut same_role = 0;

    for case in 0..CASES {
        let request = request(&mut rng);
        let other_role = rng.random_bool(0.5);
        let (s1, s2) = if other_role {
            if rng.random_bool(0.5) {
                (artist(&mut rng), genre(&mut rng))
            } else {
                (genre(&mut rng), artist(&mut rng))
            }
        } else {
            // two sessions of one role that differ in a session variable
            loop {
                let (a, b) = if rng.random_bool(0.5) {
                    (artist(&mut rng), artist(&mut rng))
                } else {
                    (genre(&mut rng), genre(&mut rng))
                };
                if a.variables != b.variables {
                    break (a, b);
                }
            }
        };

        let caches = fixture.caches();
        let cached1 = fixture.cached(&caches, &s1, &request);
        let cached2 = fixture.cached(&caches, &s2, &request);
        let uncached1 = fixture.uncached(&s1, &request);
        let uncached2 = fixture.uncached(&s2, &request);
        assert_eq!(cached1.operation(), &uncached1, "case {case}: session 1");
        assert_eq!(cached2.operation(), &uncached2, "case {case}: session 2");

        caches.run_pending_tasks();
        let entries = caches.normalized_size().entries;
        if other_role {
            different_roles += 1;
            assert_ne!(key(&s1, &request), key(&s2, &request), "case {case}");
            assert!(
                !Arc::ptr_eq(&cached1, &cached2),
                "case {case}: roles shared an entry"
            );
            assert_eq!(entries, 2, "case {case}");
            if uncached1 != uncached2 {
                roles_change_the_operation += 1;
            }
        } else {
            same_role += 1;
            assert_eq!(key(&s1, &request), key(&s2, &request), "case {case}");
            assert!(
                Arc::ptr_eq(&cached1, &cached2),
                "case {case}: one role did not share"
            );
            assert_eq!(entries, 1, "case {case}");
        }

        let again = fixture.cached(&caches, &s1, &request);
        assert!(Arc::ptr_eq(&again, &cached1), "case {case}: not a hit");
        assert_eq!(again.operation(), &uncached1, "case {case}: the hit");
    }

    assert!(different_roles > CASES / 3 && same_role > CASES / 3);
    // A key that left out the role would fail the cases where the role
    // changes the operation; there must be such cases.
    assert!(
        roles_change_the_operation > different_roles / 2,
        "only {roles_change_the_operation} of {different_roles} cases with two roles normalized differently"
    );
}

#[test]
fn variable_values_change_the_operation() {
    // A key that left out the values would fail here.
    let fixture = fixture();
    let s = session("genre", &[("x-mokeql-genre-id", "1")]);
    let with = |genre_id: i64| {
        RawRequest {
        operation_name: None,
        query: "query TracksByGenre($genreId: Int!) { Track(where: {GenreId: {_eq_opendd: $genreId}}, limit: 50) { Name } }".to_string(),
        variables: Some(serde_json::from_value(json!({ "genreId": genre_id })).unwrap()),
    }
    };
    let (one, two) = (with(1), with(2));
    assert_ne!(fixture.uncached(&s, &one), fixture.uncached(&s, &two));

    let caches = fixture.caches();
    assert_eq!(
        fixture.cached(&caches, &s, &one).operation(),
        &fixture.uncached(&s, &one)
    );
    assert_eq!(
        fixture.cached(&caches, &s, &two).operation(),
        &fixture.uncached(&s, &two)
    );
    caches.run_pending_tasks();
    assert_eq!(caches.normalized_size().entries, 2);
}

#[test]
fn errors_are_never_cached() {
    let fixture = fixture();
    let s = session("artist", &[("x-mokeql-artist-id", "1")]);
    let caches = fixture.caches();
    let raw = |query: &str| RawRequest {
        operation_name: None,
        query: query.to_string(),
        variables: None,
    };

    // A parse error: nothing is inserted.
    let unparsable = raw("query { Album(");
    for _ in 0..2 {
        assert!(
            parse_and_normalize(
                Some(&caches),
                &fixture.schema,
                &s,
                &unparsable,
                &fixture.flags
            )
            .is_err()
        );
    }
    caches.run_pending_tasks();
    assert_eq!(caches.normalized_size().entries, 0);

    // A validation error: nothing is inserted either.
    let invalid = raw("query { NoSuchField }");
    for _ in 0..2 {
        assert!(
            parse_and_normalize(Some(&caches), &fixture.schema, &s, &invalid, &fixture.flags)
                .is_err()
        );
    }
    // So does a variable of the wrong type.
    let wrong_type = RawRequest {
        variables: Some(serde_json::from_value(json!({ "albumId": "one" })).unwrap()),
        ..raw("query Q($albumId: Int!) { AlbumByID(AlbumId: $albumId) { Title } }")
    };
    for _ in 0..2 {
        assert!(
            parse_and_normalize(
                Some(&caches),
                &fixture.schema,
                &s,
                &wrong_type,
                &fixture.flags
            )
            .is_err()
        );
    }
    caches.run_pending_tasks();
    assert_eq!(caches.normalized_size().entries, 0);
}

impl Fixture {
    /// Through the id path: `text` is sent with the id when `registers`, else the id alone.
    fn by_id(
        &self,
        caches: &Tier1Caches,
        session: &Session,
        request: &RawRequest,
        registers: bool,
    ) -> Result<CachedOperation, PersistedQueryNotFound> {
        let persisted = Persisted {
            digest: Digest::of(&request.query),
            registers,
        };
        let sent = RawRequest {
            query: if registers {
                request.query.clone()
            } else {
                String::new()
            },
            ..request.clone()
        };
        match parse_and_normalize_request(
            Some(caches),
            &self.schema,
            session,
            &sent,
            Some(persisted),
            &self.flags,
        ) {
            Ok(Ok(NormalizedRequest::Cached(operation))) => Ok(operation),
            Ok(Ok(NormalizedRequest::Uncached(_))) => panic!("caches were given"),
            Ok(Err(not_found)) => Err(not_found),
            Err(e) => panic!("{} failed by id: {e}", request.query),
        }
    }
}

const ID_CASES: usize = 2_000;

#[test]
fn ids_share_an_entry_only_within_a_role() {
    let fixture = fixture();
    let mut rng = StdRng::seed_from_u64(SEED + 90);
    let mut different_roles = 0;
    let mut roles_change_the_operation = 0;

    for case in 0..ID_CASES {
        let request = request(&mut rng);
        let other_role = rng.random_bool(0.5);
        let (s1, s2) = match (other_role, rng.random_bool(0.5)) {
            (true, true) => (artist(&mut rng), genre(&mut rng)),
            (true, false) => (genre(&mut rng), artist(&mut rng)),
            (false, true) => (artist(&mut rng), artist(&mut rng)),
            (false, false) => (genre(&mut rng), genre(&mut rng)),
        };
        let caches = fixture.caches();

        // Nothing held yet: an id alone is not found.
        assert_eq!(
            fixture.by_id(&caches, &s1, &request, false).err(),
            Some(PersistedQueryNotFound),
            "case {case}"
        );
        // Session 1 registers; session 2 sends the id alone, from the store.
        let registered = fixture.by_id(&caches, &s1, &request, true).unwrap();
        let by_id = fixture.by_id(&caches, &s2, &request, false).unwrap();
        let uncached1 = fixture.uncached(&s1, &request);
        let uncached2 = fixture.uncached(&s2, &request);
        assert_eq!(
            registered.operation(),
            &uncached1,
            "case {case}: registered"
        );
        assert_eq!(by_id.operation(), &uncached2, "case {case}: by id");
        // The text-form entry of the same request agrees.
        assert_eq!(
            fixture.cached(&caches, &s1, &request).operation(),
            &uncached1,
            "case {case}: text"
        );

        if other_role {
            different_roles += 1;
            assert!(
                !Arc::ptr_eq(&registered, &by_id),
                "case {case}: roles shared an id-form entry"
            );
            if uncached1 != uncached2 {
                roles_change_the_operation += 1;
            }
        } else {
            assert!(
                Arc::ptr_eq(&registered, &by_id),
                "case {case}: one role did not share"
            );
        }
        // Session 1 again, by id alone: a hit on its own entry.
        let again = fixture.by_id(&caches, &s1, &request, false).unwrap();
        assert!(Arc::ptr_eq(&again, &registered), "case {case}: not a hit");
        caches.run_pending_tasks();
        assert_eq!(caches.persisted_size().entries, 1, "case {case}");
    }

    assert!(different_roles > ID_CASES / 3);
    assert!(
        roles_change_the_operation > different_roles / 2,
        "only {roles_change_the_operation} of {different_roles} cases with two roles normalized differently"
    );
}

#[test]
fn text_that_fails_is_never_stored() {
    let fixture = fixture();
    let s = session("artist", &[("x-mokeql-artist-id", "1")]);
    let caches = fixture.caches();
    for text in ["query { Album(", "query { NoSuchField }"] {
        let request = RawRequest {
            operation_name: None,
            query: text.to_string(),
            variables: None,
        };
        let persisted = Persisted {
            digest: Digest::of(text),
            registers: true,
        };
        assert!(
            parse_and_normalize_request(
                Some(&caches),
                &fixture.schema,
                &s,
                &request,
                Some(persisted),
                &fixture.flags
            )
            .is_err(),
            "{text}"
        );
        assert_eq!(
            fixture.by_id(&caches, &s, &request, false).err(),
            Some(PersistedQueryNotFound),
            "{text}"
        );
    }
    caches.run_pending_tasks();
    assert_eq!(caches.persisted_size().entries, 0);
    assert_eq!(caches.normalized_size().entries, 0);
}
