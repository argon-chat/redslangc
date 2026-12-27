use redslang::{Compiler, Error, Request, Severity, Target};
use serde_json::{Value, json};

const ENTRY: &str = r#"[shader("compute")][numthreads(1,1,1)] void main() {}"#;

fn named<'a>(list: &'a Value, name: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == name)
        .unwrap_or_else(|| panic!("{name} in {list}"))
}

fn declarations(compiler: &mut Compiler, source: &str, library: &str, multiplier: &str) -> Value {
    let request = Request::new("probe.slang", format!("import lib;\n{source}\n{ENTRY}"))
        .module("lib", format!("module lib; {library}"))
        .define("MULTIPLIER", multiplier)
        .target(Target::Wgsl)
        .declarations(true);
    let output = compiler.compile_cached(&request).unwrap();
    serde_json::from_str(&output.declarations.unwrap()).unwrap()
}

#[test]
fn first_token_documentation_and_source_defaults_survive_preprocessing() {
    let source = "/// Normalize a value.\nfloat normalizeValue(float x) { return x; }\n#define GAIN 3.0\nfloat adjust(float x = GAIN + 2.0) {return x;}";
    let request = Request::new("source.slang", source)
        .target(Target::Wgsl)
        .declarations(true);
    let output = Compiler::new().unwrap().compile(&request).unwrap();
    let result: Value = serde_json::from_str(&output.declarations.unwrap()).unwrap();
    let list = &result["modules"][0]["declarations"];
    assert_eq!(
        list[0]["documentation"].as_str().unwrap().trim(),
        "Normalize a value."
    );
    assert_eq!(list[1]["children"][0]["defaultExpression"], "GAIN + 2.0");
}

#[test]
fn callable_metadata_and_generic_signatures() {
    let source = r#"
        [__AttributeUsage(_AttributeTargets.Param)] struct DefaultAttribute { float n; };
        namespace optics {
            interface IColor {}
            struct Lens {
                struct Sample { float value; };
                /// Adjust a sample.
                Sample adjust(in Sample v, out float a, inout float b, [Default(4.0)] float gain = 1.0 + 2.0) {
                    a = v.value; b *= gain; return v;
                }
            };
            void copy(__ref float x, __borrow float y) { x = y; }
            T choose<T: IColor, let N : uint>(T x) { return x; }
            T test<T>(T x) where optional T : IColor { return x; }
        }
    "#;
    let result = declarations(&mut Compiler::new().unwrap(), source, "", "1");
    let list = &named(&result["modules"], "probe")["declarations"];
    let ns = &named(list, "optics")["children"];
    let method = named(&named(ns, "Lens")["children"], "adjust");
    assert_eq!(method["fullName"], "optics.Lens.adjust");
    assert_eq!(
        method["documentation"].as_str().unwrap().trim(),
        "Adjust a sample."
    );
    let args = &method["children"];
    assert_eq!(method["returnType"], args[0]["typeInfo"]);
    assert_eq!(method["returnType"]["fullName"], "optics.Lens.Sample");
    assert_eq!(args[0]["direction"], "in");
    assert_eq!(args[1]["direction"], "out");
    assert_eq!(args[2]["direction"], "inout");
    assert_eq!(args[2]["hasDefault"], false);
    assert_eq!(args[3]["hasDefault"], true);
    assert_eq!(args[3]["defaultExpression"], "1.0 + 2.0");
    assert_eq!(args[3]["userAttribs"][0]["name"], "Default");
    assert_eq!(
        args[3]["userAttribs"][0]["arguments"][0].as_f64(),
        Some(4.0)
    );
    let copy = &named(ns, "copy")["children"];
    assert_eq!(copy[0]["direction"], "ref");
    assert_eq!(copy[1]["direction"], "borrow");
    let generic = named(ns, "choose");
    let inner = &generic["children"][0];
    assert_eq!(inner["fullName"], generic["fullName"]);
    assert_eq!(inner["returnType"]["fullName"], "T");
    assert_eq!(
        generic["genericParameters"][0],
        json!({"name":"T","kind":"type"})
    );
    assert_eq!(generic["genericParameters"][1]["name"], "N");
    assert_eq!(generic["genericParameters"][1]["type"]["fullName"], "uint");
    assert_eq!(
        generic["constraints"][0]["sup"]["fullName"],
        "optics.IColor"
    );
    assert_eq!(generic["constraints"][0]["optional"], false);
    let constraint = &named(ns, "test")["constraints"][0];
    assert_eq!(constraint["where"], true);
    assert_eq!(constraint["optional"], true);
    assert_eq!(constraint["sub"]["fullName"], "T");
}

#[test]
fn fingerprints_follow_resolved_edges_only() {
    let mut compiler = Compiler::new().unwrap();
    let source = "float evaluate(float x = 2.0) { return helper(x); }";
    let library = "public static const float k = 3.0; public float helper(float x){return x*k*MULTIPLIER;} public int helper(int x){return x;}";
    let mut run = |source: &str, library: &str, multiplier: &str| {
        let result = declarations(&mut compiler, source, library, multiplier);
        let eval = named(
            &named(&result["modules"], "probe")["declarations"],
            "evaluate",
        );
        let lib = &named(&result["modules"], "lib")["declarations"];
        let helper = named(lib, "helper");
        assert_ne!(helper["id"], lib[2]["id"]);
        assert_eq!(eval["references"], json!([helper["id"]]));
        assert_eq!(helper["references"], json!([lib[0]["id"]]));
        assert!(eval["fingerprint"].is_string());
        (eval["id"].clone(), eval["fingerprint"].clone())
    };
    let original = run(source, library, "2");
    assert_eq!(original, run(source, library, "2"));
    assert_eq!(
        original,
        run(
            "\n/// docs\nfloat evaluate( float x=2.0 ){/* note */ return helper( x );}\nvoid other() {}",
            library,
            "2"
        )
    );
    assert_eq!(
        original,
        run(source, &library.replace("return x;", "return x+1;"), "2")
    );
    for changed in [
        run(&source.replace("helper(x)", "helper(x)+1"), library, "2"),
        run(&source.replace("2.0", "4.0"), library, "2"),
        run(source, &library.replace("x*k", "x+k"), "2"),
        run(source, &library.replace("3.0", "5.0"), "2"),
        run(source, library, "3"),
    ] {
        assert_eq!(original.0, changed.0);
        assert_ne!(original.1, changed.1);
    }
}

#[test]
fn type_dependencies_and_grouped_constants_are_independent() {
    let mut compiler = Compiler::new().unwrap();
    let source =
        "struct Sample { float x; }; static const int a=1,b=2; float read(Sample s){return s.x+a;}";
    let mut run = |s: &str| {
        let result = declarations(&mut compiler, s, "", "1");
        let list = &named(&result["modules"], "probe")["declarations"];
        let read = named(list, "read");
        assert!(
            read["references"]
                .as_array()
                .unwrap()
                .contains(&named(list, "Sample")["id"])
        );
        read["fingerprint"].clone()
    };
    let original = run(source);
    assert_eq!(original, run(&source.replace("b=2", "b=3")));
    assert_ne!(original, run(&source.replace("a=1", "a=3")));
    assert_ne!(
        original,
        run(&source.replace("float x;", "float x; float y;"))
    );
}

#[test]
fn cyclic_enum_dependencies_include_external_constants() {
    let mut compiler = Compiler::new().unwrap();
    let mut run = |value| {
        let source = format!(
            "static const int base = {value}; enum Mode {{ A = base, B }}; int read() {{return int(Mode.B);}}"
        );
        let result = declarations(&mut compiler, &source, "", "1");
        let list = &named(&result["modules"], "probe")["declarations"];
        let mode = named(list, "Mode");
        let case = named(&mode["children"], "B");
        assert!(case["references"].as_array().unwrap().contains(&mode["id"]));
        assert!(mode["references"].as_array().unwrap().contains(&case["id"]));
        named(list, "read")["fingerprint"].clone()
    };
    assert_ne!(run(1), run(2));
}

#[test]
fn conformance_in_a_cached_module_keeps_its_location() {
    let mut compiler = Compiler::new().unwrap();
    let request = |extra: &str| {
        Request::new("probe.slang", format!("import lib;\n{extra}\n{ENTRY}"))
            .module(
                "lib",
                "module lib; public interface I {}\npublic struct A : I {};",
            )
            .target(Target::Wgsl)
    };
    compiler.compile_cached(&request("")).unwrap();
    compiler.compile_cached(&request("")).unwrap();
    assert_eq!(compiler.cache_use(), redslang::CacheUse::Hit);
    let Err(Error::Compile { diagnostics, .. }) =
        compiler.compile_cached(&request("extension A : I {}"))
    else {
        panic!()
    };
    for file in ["probe.slang", "lib.slang"] {
        assert!(
            diagnostics
                .items
                .iter()
                .any(|d| d.file.as_deref() == Some(file)
                    && d.line == Some(2)
                    && d.column.is_some()),
            "{diagnostics:?}"
        );
    }
}

#[test]
fn repeated_conformances_are_errors_without_reflection() {
    for source in [
        "interface I {}\nstruct A : I,\n I {};",
        "interface I {}\nstruct A : I {};\nextension A : I {}",
    ] {
        let request =
            Request::new("repeat.slang", format!("{source}\n{ENTRY}")).target(Target::Hlsl);
        let Err(Error::Compile { diagnostics, .. }) = Compiler::new().unwrap().compile(&request)
        else {
            panic!()
        };
        assert!(
            diagnostics
                .items
                .iter()
                .any(|d| d.severity == Severity::Error && d.code == Some(56118))
        );
        for line in [2, 3] {
            assert!(
                diagnostics
                    .items
                    .iter()
                    .any(|d| d.file.as_deref() == Some("repeat.slang")
                        && d.line == Some(line)
                        && d.column.is_some())
            );
        }
    }
}
