//! CommonJS: require() imports and module.exports / exports.x / alias / mixin exports.

use flowmap_core::build::build_index;
use std::path::PathBuf;

fn project(files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("flowmap-cjs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("package.json"), "{}").unwrap();
    for (rel, text) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    root
}

#[test]
fn follows_require_and_module_exports() {
    let root = project(&[
        ("src/app.js", "const express = require('express');\nconst app = express();\napp.use('/api/users', require('./routes/users'));\nmodule.exports = app;\n"),
        // require('express').Router(), alias-exported controller, a namespace path
        (
            "src/routes/users.js",
            "const router = require('express').Router();\nconst { requireLogin } = require('../middleware');\nconst controllers = require('../controllers');\nrouter.put('/:uid/email', requireLogin, controllers.users.changeEmail);\nmodule.exports = router;\n",
        ),
        ("src/middleware/index.js", "exports.requireLogin = function (req, res, next) { next(); };\n"),
        ("src/controllers/index.js", "module.exports = { users: require('./users') };\n"),
        (
            "src/controllers/users.js",
            "const user = require('../user');\nconst Users = module.exports;\nUsers.changeEmail = async (req, res) => {\n  await user.updateEmail(req.params.uid, req.body.email);\n  res.json({});\n};\n",
        ),
        // module with mixins: require('./email')(User)
        ("src/user/index.js", "const User = module.exports;\nrequire('./email')(User);\n"),
        (
            "src/user/email.js",
            "const validator = require('../validator');\nmodule.exports = function (User) {\n  User.updateEmail = async function (uid, email) {\n    if (!validator.isEmail(email)) throw new Error('invalid');\n    return db.setField(uid, 'email', email);\n  };\n};\n",
        ),
        // module.exports = { fn }
        ("src/validator.js", "function isEmail(s) { return /@/.test(s); }\nmodule.exports = { isEmail };\n"),
    ]);
    let (index, _) = build_index(&root).unwrap();
    let flow = index.flows.iter().find(|f| f.method == "PUT").unwrap_or_else(|| panic!("no PUT flow: {:?}", index.flows.iter().map(|f| &f.path).collect::<Vec<_>>()));
    assert_eq!(flow.path, "/api/users/:uid/email");
    let steps: Vec<(&str, &str)> = flow.steps.iter().map(|s| (s.role.as_str(), index.nodes[&s.id].name.as_str())).collect();
    assert_eq!(
        steps,
        [("middleware", "requireLogin"), ("handler", "Users.changeEmail"), ("call", "User.updateEmail"), ("call", "isEmail")],
        "{steps:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}
