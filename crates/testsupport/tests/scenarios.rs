use std::path::Path;
use std::time::Duration;
use testsupport::clock::{Clock, ManualClock};
use testsupport::model::{ModelEvent, ModelStream, ScriptedModel, Step};
use testsupport::persistence::{Fault, MemoryStore, Persistence};
use testsupport::process::{CommandStep, FixtureProcess, Reply};

fn child() -> FixtureProcess {
    let mut child = FixtureProcess::spawn(
        Path::new(env!("CARGO_BIN_EXE_wisp-fixture-child")),
        Duration::from_secs(5),
    )
    .expect("fixture child starts");
    assert_eq!(child.receive().expect("fixture child ready"), Reply::Ready);
    child
}

#[test]
fn subprocess_stream_cancel_and_death_are_acknowledgement_driven() {
    for _ in 0..3 {
        let mut process = child();
        assert_eq!(
            process.request(CommandStep::Next).unwrap(),
            Reply::Chunk(b"a".to_vec())
        );
        assert_eq!(
            process.request(CommandStep::Next).unwrap(),
            Reply::Chunk(b"b".to_vec())
        );
        assert_eq!(process.request(CommandStep::Next).unwrap(), Reply::Finished);
        process.stop().unwrap();
        assert_eq!(process.stop().unwrap(), process.stop().unwrap());

        let mut process = child();
        assert_eq!(
            process.request(CommandStep::Next).unwrap(),
            Reply::Chunk(b"a".to_vec())
        );
        assert_eq!(
            process.request(CommandStep::Cancel).unwrap(),
            Reply::Cancelled
        );
        assert_eq!(process.receive().unwrap(), Reply::Eof);
        assert!(process.stop().unwrap().success());

        let mut process = child();
        assert_eq!(
            process.request(CommandStep::Next).unwrap(),
            Reply::Chunk(b"a".to_vec())
        );
        assert_eq!(process.request(CommandStep::Die).unwrap(), Reply::Eof);
        assert_eq!(process.stop().unwrap().code(), Some(23));
    }
}

#[test]
fn scripted_stream_and_persistence_faults_replay_identically() {
    fn scenario() -> (Vec<ModelEvent>, Vec<u8>) {
        let mut clock = ManualClock::default();
        let mut model = ScriptedModel::new(vec![
            Step::WaitUntil(7),
            Step::Chunk(b"fact".to_vec()),
            Step::TransportDeath,
        ])
        .unwrap();
        let mut store = MemoryStore::new(64);
        let mut trace = vec![model.poll(clock.now())];
        clock.advance(7).unwrap();
        let chunk = model.poll(clock.now());
        if let ModelEvent::Chunk(bytes) = &chunk {
            store.append(bytes).unwrap();
        } else {
            panic!("script must emit its chunk");
        }
        store.inject(Fault::Sync);
        assert!(store.sync().is_err());
        assert!(store.durable_bytes().is_empty());
        trace.push(chunk);
        trace.push(model.poll(clock.now()));
        store.crash();
        (trace, store.bytes().to_vec())
    }
    let expected = (
        vec![
            ModelEvent::Pending,
            ModelEvent::Chunk(b"fact".to_vec()),
            ModelEvent::TransportDied,
        ],
        vec![],
    );
    assert_eq!(scenario(), expected);
    assert_eq!(scenario(), expected);
}

#[test]
fn clock_model_and_store_recover_after_crash_without_sleeps() {
    // Turn 1: chunk lands but sync fails; nothing becomes durable.
    let mut clock = ManualClock::default();
    let mut model =
        ScriptedModel::new(vec![Step::Chunk(b"turn-1".to_vec()), Step::Finish]).unwrap();
    let mut store = MemoryStore::new(64);
    if let ModelEvent::Chunk(bytes) = model.poll(clock.now()) {
        store.append(&bytes).unwrap();
    } else {
        panic!("first poll must emit the scripted chunk");
    }
    store.inject(Fault::Sync);
    assert!(store.sync().is_err(), "injected failure must surface");
    assert_eq!(
        store.durable_bytes(),
        b"",
        "failed sync must not acknowledge"
    );
    assert_eq!(model.poll(clock.now()), ModelEvent::Finished);

    // Recovery uses the same interfaces, no sleeps: the next synced write is
    // durable and the scripted clock wait still governs the stream.
    store.crash();
    assert_eq!(store.bytes(), b"");
    let mut model = ScriptedModel::new(vec![
        Step::WaitUntil(5),
        Step::Chunk(b"turn-2".to_vec()),
        Step::Finish,
    ])
    .unwrap();
    assert_eq!(model.poll(clock.now()), ModelEvent::Pending);
    clock.advance(5).unwrap();
    if let ModelEvent::Chunk(bytes) = model.poll(clock.now()) {
        store.append(&bytes).unwrap();
    } else {
        panic!("recovered stream must emit its scripted chunk");
    }
    store.sync().unwrap();
    assert_eq!(store.durable_bytes(), b"turn-2");
    assert_eq!(model.poll(clock.now()), ModelEvent::Finished);
}

#[test]
fn spawn_validation_and_drop_cleanup() {
    assert!(FixtureProcess::spawn(Path::new(""), Duration::ZERO).is_err());
    assert!(FixtureProcess::spawn(Path::new(""), Duration::from_secs(31)).is_err());
    // The idle child blocks on stdin; Drop must kill/reap it without a sleep.
    drop(child());
}
