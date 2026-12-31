use crate::descriptor::env::{merge_env, order_env_for_profiles, reorder_env};
use crate::descriptor::load;
use crate::environment;
use crate::types::{
    EnvValue, EnvValueConditioned, EnvValueDecode, EnvValuePathGlob, EnvValueScript,
};
use indexmap::IndexMap;
use std::collections::HashMap;

#[test]
fn merge_env_both_empty() {
    let map1 = IndexMap::<String, EnvValue>::new();
    let map2 = IndexMap::<String, EnvValue>::new();

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 0);
}

#[test]
fn merge_env_reorder() {
    let mut map1 = IndexMap::new();
    map1.insert("env2".to_owned(), EnvValue::Value("${env1}".to_owned()));

    let mut map2 = IndexMap::new();
    map2.insert("env1".to_owned(), EnvValue::Value("x".to_owned()));

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 2);
    assert_eq!(output.get_index(0).unwrap().0.as_str(), "env1");
    assert_eq!(output.get_index(1).unwrap().0.as_str(), "env2");
}

#[test]
fn merge_env_reorder_list() {
    let mut map1 = IndexMap::new();
    map1.insert(
        "env2".to_owned(),
        EnvValue::List(vec![
            "${env1}".to_owned(),
            "${env3}".to_owned(),
            "4".to_owned(),
        ]),
    );
    map1.insert("env3".to_owned(), EnvValue::Value("4".to_owned()));

    let mut map2 = IndexMap::new();
    map2.insert("env1".to_owned(), EnvValue::Value("${env3}".to_owned()));

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 3);
    assert_eq!(output.get_index(0).unwrap().0.as_str(), "env3");
    assert_eq!(output.get_index(1).unwrap().0.as_str(), "env1");
    assert_eq!(output.get_index(2).unwrap().0.as_str(), "env2");
}

#[test]
fn merge_env_reorder_script() {
    let mut map1 = IndexMap::new();
    map1.insert(
        "env2".to_owned(),
        EnvValue::Script(EnvValueScript {
            script: vec!["echo $env1".to_owned(), "echo ${env3} + $env3".to_owned()],
            multi_line: None,
            condition: None,
            depends_on: None,
        }),
    );
    map1.insert("env3".to_owned(), EnvValue::Value("4".to_owned()));

    let mut map2 = IndexMap::new();
    map2.insert("env1".to_owned(), EnvValue::Value("${env3}".to_owned()));

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 3);
    assert_eq!(output.get_index(0).unwrap().0.as_str(), "env3");
    assert_eq!(output.get_index(1).unwrap().0.as_str(), "env1");
    assert_eq!(output.get_index(2).unwrap().0.as_str(), "env2");
}

#[test]
fn merge_env_reorder_script_explicit() {
    let mut map1 = IndexMap::new();
    map1.insert(
        "env2".to_owned(),
        EnvValue::Script(EnvValueScript {
            script: vec!["echo $env1".to_owned()],
            multi_line: None,
            condition: None,
            depends_on: Some(vec!["env1".to_owned()]),
        }),
    );
    map1.insert("env1".to_owned(), EnvValue::Value("4".to_owned()));

    let map2 = IndexMap::new();

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 2);
    assert_eq!(output.get_index(0).unwrap().0.as_str(), "env1");
    assert_eq!(output.get_index(1).unwrap().0.as_str(), "env2");
}

#[test]
fn merge_env_reorder_path() {
    let mut map1 = IndexMap::new();
    map1.insert(
        "env2".to_owned(),
        EnvValue::PathGlob(EnvValuePathGlob {
            glob: "./**/${env1}/profile.txt".to_string(),
            include_files: None,
            include_dirs: None,
            ignore_type: None,
        }),
    );
    map1.insert("env1".to_owned(), EnvValue::Value("4".to_owned()));

    let map2 = IndexMap::new();

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 2);
    assert_eq!(output.get_index(0).unwrap().0.as_str(), "env1");
    assert_eq!(output.get_index(1).unwrap().0.as_str(), "env2");
}

#[test]
fn merge_env_reorder_conditional() {
    let mut map1 = IndexMap::new();
    map1.insert(
        "env2".to_owned(),
        EnvValue::Conditional(EnvValueConditioned {
            value: "${env1}".to_string(),
            condition: None,
        }),
    );
    map1.insert("env1".to_owned(), EnvValue::Value("4".to_owned()));

    let map2 = IndexMap::new();

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 2);
    assert_eq!(output.get_index(0).unwrap().0.as_str(), "env1");
    assert_eq!(output.get_index(1).unwrap().0.as_str(), "env2");
}

#[test]
fn merge_env_reorder_internal() {
    let mut map1 = IndexMap::new();
    map1.insert("env3".to_owned(), EnvValue::Value("${env2}".to_owned()));
    map1.insert("env2".to_owned(), EnvValue::Value("${env1}".to_owned()));

    let mut map2 = IndexMap::new();
    map2.insert("env1".to_owned(), EnvValue::Value("x".to_owned()));

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 3);
    assert_eq!(output.get_index(0).unwrap().0.as_str(), "env1");
    assert_eq!(output.get_index(1).unwrap().0.as_str(), "env2");
    assert_eq!(output.get_index(2).unwrap().0.as_str(), "env3");
}

#[test]
fn merge_env_cycle() {
    let mut map1 = IndexMap::new();
    map1.insert("env2".to_owned(), EnvValue::Value("${env1}".to_owned()));

    let mut map2 = IndexMap::new();
    map2.insert("env1".to_owned(), EnvValue::Value("${env2}".to_owned()));

    let output = merge_env(&map1, &map2)
        .expect_err("should have cycle")
        .to_string();
    assert!(output.ends_with("env2 -> env1 -> env2.") || output.ends_with("env1 -> env2 -> env1."));
}

#[test]
fn merge_env_no_cycle_if_pointing_to_self_not_external() {
    let map1 = IndexMap::<String, EnvValue>::new();
    let mut map2 = IndexMap::<String, EnvValue>::new();

    map2.insert("test".to_string(), EnvValue::Value("${test}".to_string()));

    let output = merge_env(&map1, &map2)
        .expect_err("should have cycle")
        .to_string();
    assert!(output.ends_with("test -> test."));
}

#[test]
fn merge_env_no_cycle_if_pointing_to_self_external() {
    let map1 = IndexMap::<String, EnvValue>::new();
    let mut map2 = IndexMap::<String, EnvValue>::new();

    envmnt::set(
        "merge_env_no_cycle_if_pointing_to_self_external",
        "env_value",
    );

    map2.insert(
        "merge_env_no_cycle_if_pointing_to_self_external".to_string(),
        EnvValue::Value("${merge_env_no_cycle_if_pointing_to_self_external}".to_string()),
    );

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 1);
    let value = output
        .get("merge_env_no_cycle_if_pointing_to_self_external")
        .unwrap();
    match value {
        EnvValue::Value(value_string) => assert_eq!(
            value_string,
            &"${merge_env_no_cycle_if_pointing_to_self_external}".to_string()
        ),
        _ => panic!("wrong value type"),
    };
}

#[test]
fn merge_env_first_empty() {
    let map1 = IndexMap::<String, EnvValue>::new();
    let mut map2 = IndexMap::<String, EnvValue>::new();

    map2.insert("test".to_string(), EnvValue::Value("value".to_string()));

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 1);
    let value = output.get("test").unwrap();
    match value {
        EnvValue::Value(value_string) => assert_eq!(value_string, &"value".to_string()),
        _ => panic!("wrong value type"),
    };
}

#[test]
fn merge_env_second_empty() {
    let mut map1 = IndexMap::<String, EnvValue>::new();
    let map2 = IndexMap::<String, EnvValue>::new();

    map1.insert("test".to_string(), EnvValue::Value("value".to_string()));

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 1);
    let value = output.get("test").unwrap();
    match value {
        EnvValue::Value(value_string) => assert_eq!(value_string, &"value".to_string()),
        _ => panic!("wrong value type"),
    };
}

#[test]
fn merge_env_both_with_values() {
    let mut map1 = IndexMap::<String, EnvValue>::new();
    let mut map2 = IndexMap::<String, EnvValue>::new();

    map1.insert("test1".to_string(), EnvValue::Value("value1".to_string()));
    map1.insert("test21".to_string(), EnvValue::Value("value11".to_string()));
    map2.insert("test21".to_string(), EnvValue::Value("value21".to_string()));
    map2.insert("test22".to_string(), EnvValue::Value("value22".to_string()));

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 3);
    let mut value = output.get("test1").unwrap();
    match value {
        EnvValue::Value(value_string) => assert_eq!(value_string, &"value1".to_string()),
        _ => panic!("wrong value type"),
    };
    value = output.get("test21").unwrap();
    match value {
        EnvValue::Value(value_string) => assert_eq!(value_string, &"value21".to_string()),
        _ => panic!("wrong value type"),
    };
    value = output.get("test22").unwrap();
    match value {
        EnvValue::Value(value_string) => assert_eq!(value_string, &"value22".to_string()),
        _ => panic!("wrong value type"),
    };
}

#[test]
fn merge_env_both_with_sub_envs() {
    let mut map1 = IndexMap::<String, EnvValue>::new();
    let mut map2 = IndexMap::<String, EnvValue>::new();

    map1.insert("test1".to_string(), EnvValue::Value("value1".to_string()));
    map1.insert("test21".to_string(), EnvValue::Value("value11".to_string()));
    map2.insert("test21".to_string(), EnvValue::Value("value21".to_string()));
    map2.insert("test22".to_string(), EnvValue::Value("value22".to_string()));

    let mut base_profile = IndexMap::<String, EnvValue>::new();
    let mut extended_profile = IndexMap::<String, EnvValue>::new();
    let mut extended_profile2 = IndexMap::<String, EnvValue>::new();

    base_profile.insert("base1".to_string(), EnvValue::Value("base1".to_string()));
    base_profile.insert("base2".to_string(), EnvValue::Value("base2".to_string()));
    extended_profile.insert(
        "base1".to_string(),
        EnvValue::Value("extended1".to_string()),
    );
    extended_profile.insert(
        "extended2".to_string(),
        EnvValue::Value("extended2".to_string()),
    );

    extended_profile2.insert("test".to_string(), EnvValue::Value("test1".to_string()));

    map1.insert("myprofile".to_string(), EnvValue::Profile(base_profile));
    map2.insert("myprofile".to_string(), EnvValue::Profile(extended_profile));
    map2.insert(
        "myprofile2".to_string(),
        EnvValue::Profile(extended_profile2),
    );

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 5);
    let mut value = output.get("test1").unwrap();
    match value {
        EnvValue::Value(value_string) => assert_eq!(value_string, &"value1".to_string()),
        _ => panic!("wrong value type"),
    };
    value = output.get("test21").unwrap();
    match value {
        EnvValue::Value(value_string) => assert_eq!(value_string, &"value21".to_string()),
        _ => panic!("wrong value type"),
    };
    value = output.get("test22").unwrap();
    match value {
        EnvValue::Value(value_string) => assert_eq!(value_string, &"value22".to_string()),
        _ => panic!("wrong value type"),
    };
    let mut sub_env_type = output.get("myprofile").unwrap();
    match sub_env_type {
        EnvValue::Profile(sub_env) => {
            assert_eq!(sub_env.len(), 3);
            value = sub_env.get("base1").unwrap();
            match value {
                EnvValue::Value(value_string) => {
                    assert_eq!(value_string, &"extended1".to_string())
                }
                _ => panic!("wrong value type"),
            };
            value = sub_env.get("base2").unwrap();
            match value {
                EnvValue::Value(value_string) => {
                    assert_eq!(value_string, &"base2".to_string())
                }
                _ => panic!("wrong value type"),
            };
            value = sub_env.get("extended2").unwrap();
            match value {
                EnvValue::Value(value_string) => {
                    assert_eq!(value_string, &"extended2".to_string())
                }
                _ => panic!("wrong value type"),
            };
        }
        _ => panic!("wrong value type"),
    }
    sub_env_type = output.get("myprofile2").unwrap();
    match sub_env_type {
        EnvValue::Profile(sub_env) => {
            assert_eq!(sub_env.len(), 1);
            value = sub_env.get("test").unwrap();
            match value {
                EnvValue::Value(value_string) => {
                    assert_eq!(value_string, &"test1".to_string())
                }
                _ => panic!("wrong value type"),
            };
        }
        _ => panic!("wrong value type"),
    }
}

#[test]
fn merge_env_both_skip_current_task_env() {
    let mut map1 = IndexMap::<String, EnvValue>::new();
    let mut map2 = IndexMap::<String, EnvValue>::new();

    map1.insert("test1".to_string(), EnvValue::Value("value1".to_string()));
    map1.insert(
        "CARGO_MAKE_CURRENT_TASK_TEST".to_string(),
        EnvValue::Value("test1".to_string()),
    );
    map2.insert("test1".to_string(), EnvValue::Value("value2".to_string()));
    map2.insert(
        "CARGO_MAKE_CURRENT_TASK_TEST".to_string(),
        EnvValue::Value("test2".to_string()),
    );

    let output = merge_env(&map1, &map2).expect("should have no cycle");
    assert_eq!(output.len(), 2);
    let mut value = output.get("test1").unwrap();
    match value {
        EnvValue::Value(value_string) => assert_eq!(value_string, &"value2".to_string()),
        _ => panic!("wrong value type"),
    };
    value = output.get("CARGO_MAKE_CURRENT_TASK_TEST").unwrap();
    match value {
        EnvValue::Value(value_string) => assert_eq!(value_string, &"test1".to_string()),
        _ => panic!("wrong value type"),
    };
}

#[test]
#[ignore]
fn load_env_reorder() {
    let toml_file = "./src/lib/test/makefiles/env-reorder.toml";

    envmnt::remove_all(&["ENV1", "ENV2", "ENV3", "ENV4"]);
    let config = load(toml_file, true, None, false).unwrap();
    environment::set_env_for_config(config.env, None, false);

    assert!(envmnt::is_equal("ENV4", "--defined yes"));
    assert!(envmnt::is_equal("ENV3", "--amount 1 -HrA --defined yes"));
    assert!(envmnt::is_equal("ENV2", "--amount 1 -HrA --defined yes"));
    assert!(envmnt::is_equal("ENV1", "--amount 1 -HrA --defined yes"));

    envmnt::remove_all(&["ENV1", "ENV2", "ENV3", "ENV4"]);
}

#[test]
#[ignore]
fn load_env_reorder_extend() {
    let toml_file = "./src/lib/test/makefiles/env-reorder-extended.toml";

    envmnt::remove_all(&["ENV1", "ENV2", "ENV3", "ENV4", "ENV5", "ENV6"]);
    let config = load(toml_file, true, None, false).unwrap();
    environment::set_env_for_config(config.env, None, false);

    assert!(envmnt::is_equal("ENV6", "--verbose"));
    assert!(envmnt::is_equal("ENV5", "--verbose --health"));
    assert!(envmnt::is_equal("ENV4", "--verbose --health --verbose"));
    assert!(envmnt::is_equal(
        "ENV3",
        "--amount 1 -HrA --verbose --health --verbose"
    ));
    assert!(envmnt::is_equal(
        "ENV2",
        "--amount 1 -HrA --verbose --health --verbose"
    ));
    assert!(envmnt::is_equal(
        "ENV1",
        "--amount 1 -HrA --verbose --health --verbose"
    ));

    envmnt::remove_all(&["ENV1", "ENV2", "ENV3", "ENV4", "ENV5", "ENV6"]);
}

#[test]
fn reorder_env_decode_and_profile() {
    // #1222/#985: complex (decode mapping) and profile values reorder
    let mut map = IndexMap::new();
    map.insert(
        "env2".to_owned(),
        EnvValue::Decode(EnvValueDecode {
            source: "x".to_owned(),
            default_value: None,
            mapping: HashMap::from([("x".to_owned(), "${env1}".to_owned())]),
            condition: None,
        }),
    );
    let mut profile = IndexMap::new();
    profile.insert("env3".to_owned(), EnvValue::Value("${env2}".to_owned()));
    map.insert("development".to_owned(), EnvValue::Profile(profile));
    map.insert("env1".to_owned(), EnvValue::Value("4".to_owned()));

    let output = reorder_env(&map);
    let keys: Vec<&str> = output.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["env1", "env2", "development"]);
}

fn create_env_with_profiles(vars: &[(&str, &str)]) -> IndexMap<String, EnvValue> {
    let mut env = IndexMap::new();
    for (name, value) in vars {
        match name.split_once('.') {
            Some((profile, name)) => {
                let sub_env = env
                    .entry(profile.to_string())
                    .or_insert_with(|| EnvValue::Profile(IndexMap::new()));
                if let EnvValue::Profile(sub_env) = sub_env {
                    sub_env.insert(name.to_string(), EnvValue::Value(value.to_string()));
                }
            }
            None => {
                env.insert(name.to_string(), EnvValue::Value(value.to_string()));
            }
        }
    }
    env
}

fn get_order_for_profiles(vars: &[(&str, &str)], profile: &str, additional: &[&str]) -> String {
    let env = create_env_with_profiles(vars);
    let additional = additional.iter().map(|name| name.to_string()).collect();
    order_env_for_profiles(&env, profile, Some(&additional))
        .iter()
        .map(|(key, _)| key.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn order_env_for_profiles_value_from_profile() {
    // #985
    let vars = [
        ("var1", "${var2}"),
        ("var3", "${var1}"),
        ("var4", "4"),
        ("prod.var2", "2"),
        ("devel.var2", "3"),
    ];

    assert_eq!(
        get_order_for_profiles(&vars, "prod", &[]),
        "var4 prod devel var1 var3"
    );
    assert_eq!(
        get_order_for_profiles(&vars, "devel", &[]),
        "var4 prod devel var1 var3"
    );
    assert_eq!(
        get_order_for_profiles(&vars, "other", &["prod"]),
        "var4 prod devel var1 var3"
    );
    // the current profile overrides the additional profiles
    assert_eq!(
        get_order_for_profiles(&vars, "prod", &["devel"]),
        "var4 prod devel prod var1 var3"
    );
    assert_eq!(
        get_order_for_profiles(&vars, "other", &[]),
        "var1 var3 var4 prod devel"
    );
}

#[test]
fn order_env_for_profiles_default_value() {
    let vars = [("var1", "${var2:1}"), ("var3", "3"), ("prod.var2", "2")];

    assert_eq!(get_order_for_profiles(&vars, "prod", &[]), "var3 prod var1");
    assert_eq!(
        get_order_for_profiles(&vars, "other", &[]),
        "var1 var3 prod"
    );
}

#[test]
fn order_env_for_profiles_keep_order() {
    // profile env is already set before var1
    assert_eq!(
        get_order_for_profiles(
            &[("prod.var2", "2"), ("var1", "${var2}"), ("var3", "3")],
            "prod",
            &[]
        ),
        "prod var1 var3"
    );
    // var2 has a global value
    assert_eq!(
        get_order_for_profiles(
            &[("var2", "1"), ("var1", "${var2}"), ("prod.var2", "2")],
            "prod",
            &[]
        ),
        "var2 var1 prod"
    );
    // var1 is replaced by the additional profile
    assert_eq!(
        get_order_for_profiles(
            &[("var1", "${var2}"), ("prod.var2", "2"), ("prod.var1", "1")],
            "other",
            &["prod"]
        ),
        "var1 prod"
    );
}
