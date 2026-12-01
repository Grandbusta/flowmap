//! Routes registered through a project's own helper: `setupApiRoute(router, 'put', '/x', [mw], handler)`.

use flowmap_core::build::build_index;
use std::path::PathBuf;

fn project(files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("flowmap-helpers-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (rel, text) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    root
}

#[test]
fn calls_to_route_helpers_are_routes() {
    let root = project(&[
        // helpers: verb from an argument (router[verb]) and a fixed GET
        (
            "src/routes/helpers.js",
            "const helpers = module.exports;\nhelpers.setupApiRoute = function (...args) {\n  const [router, verb, name] = args;\n  const controller = args[args.length - 1];\n  router[verb](name, args[args.length - 2], controller);\n};\nhelpers.setupPageRoute = function (router, name, middlewares, controller) {\n  router.get(name, middlewares, controller);\n  router.get(`/api${name}`, middlewares, controller);\n};\n",
        ),
        // destructured from a required module; controllers injected as a parameter
        (
            "src/routes/users.js",
            "const router = require('express').Router();\nconst routeHelpers = require('./helpers');\nconst { setupApiRoute } = routeHelpers;\nmodule.exports = function (middleware, controllers) {\n  setupApiRoute(router, 'put', '/:uid/password', [middleware.ensureLoggedIn], controllers.users.changePassword);\n  routeHelpers.setupPageRoute(router, '/login', [], controllers.login);\n  return router;\n};\n",
        ),
        ("src/middleware/index.js", "exports.ensureLoggedIn = function (req, res, next) { next(); };\n"),
        ("src/controllers/index.js", "const Controllers = module.exports;\nControllers.users = require('./users');\nControllers.login = async function (req, res) { res.render('login'); };\n"),
        ("src/controllers/users.js", "const Users = module.exports;\nUsers.changePassword = async (req, res) => { res.json({}); };\n"),
        // not a helper call: a plain function taking a path string
        ("src/other.js", "function log(router, path, msg) { console.log(path, msg); }\nconst r = {};\nlog(r, '/not-a-route', 'x');\n"),
    ]);
    let (index, _) = build_index(&root).unwrap();
    let mut got: Vec<String> = index
        .flows
        .iter()
        .map(|f| {
            let h = f.steps.iter().find(|s| s.role == "handler").map(|s| index.nodes[&s.id].name.as_str()).unwrap_or("-");
            format!("{} {} -> {h}", f.method, f.path)
        })
        .collect();
    got.sort();
    assert_eq!(got, ["GET /login -> Controllers.login", "PUT /:uid/password -> Users.changePassword"], "{got:?}");
    let put = index.flows.iter().find(|f| f.method == "PUT").unwrap();
    assert!(put.steps.iter().any(|s| s.role == "middleware" && index.nodes[&s.id].name == "ensureLoggedIn"));
    let _ = std::fs::remove_dir_all(&root);
}
