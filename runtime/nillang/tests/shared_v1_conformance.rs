use serde::Deserialize;
use sha2::{Digest, Sha256};

const FIXTURE: &str = include_str!("fixtures/shared-v1.json");
const FIXTURE_SHA256: &str = "d666fa8f42751fb933815bf0dd7e65ec2e570d0b6b9b9126194503a9d3d5252a";

#[derive(Deserialize)]
struct Suite {
    version: u32,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    expression: String,
    expected: String,
}

#[test]
fn shared_v1_conformance() {
    let digest = format!("{:x}", Sha256::digest(FIXTURE.as_bytes()));
    assert_eq!(digest, FIXTURE_SHA256, "shared-v1 fixture drifted");
    let suite: Suite = serde_json::from_str(FIXTURE).expect("valid shared-v1 fixture");
    assert_eq!(suite.version, 1);
    assert!(!suite.cases.is_empty());

    for case in suite.cases {
        let source = format!(
            r#"
app SharedConformance {{
    @State result: string = ""
    on evaluate {{
        result = {}
    }}
    build() {{
        Column {{ Text(result) }}
    }}
}}
"#,
            case.expression
        );
        let bytes = nillang::compile_source(&source, "org.onuron.sharedconformance")
            .unwrap_or_else(|err| panic!("{} failed to compile: {err}", case.name));
        let mut vm = nillang::load_package(&bytes)
            .unwrap_or_else(|err| panic!("{} failed to load: {err}", case.name));
        assert!(
            vm.dispatch_event("evaluate", "tap"),
            "{}: {:?}",
            case.name,
            vm.last_error
        );
        assert_eq!(
            vm.get_state("result"),
            Some(case.expected.as_str()),
            "{}",
            case.name
        );
    }
}
