//! Fastify: route objects, shorthand routes with options, plugin prefixes, hooks, and services
//! reached through `server.decorate` + factory functions.

use flowmap_core::build::build_index;
use std::path::PathBuf;

fn project(files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("flowmap-fastify-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (rel, text) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    root
}

#[test]
fn fastify_routes_prefixes_hooks_and_services() {
    let root = project(&[
        // services: factories returning their inner functions, attached with decorate
        (
            "src/services/user-service.ts",
            "import { isValidEmail } from '../lib/email';\nexport const userServiceFactory = ({ db }: { db: any }) => {\n  const updateEmail = async (id: string, email: string) => {\n    if (!isValidEmail(email)) throw new Error('bad email');\n    return db.update(id, { email });\n  };\n  const getUser = async (id: string) => db.find(id);\n  return { updateEmail, getUser };\n};\n",
        ),
        ("src/lib/email.ts", "export function isValidEmail(e: string) { return /@/.test(e); }\n"),
        ("src/auth.ts", "export const verifyAuth = () => async (req: any) => { if (!req.headers.authorization) throw new Error('401'); };\nexport async function audit(req: any) {}\n"),
        (
            "src/server/routes/index.ts",
            "import { FastifyInstance } from 'fastify';\nimport { userServiceFactory } from '../../services/user-service';\nimport { registerV1Routes } from './v1';\nexport async function registerRoutes(server: FastifyInstance) {\n  const userService = userServiceFactory({ db: {} });\n  server.decorate('services', { user: userService });\n  await server.register(registerV1Routes, { prefix: '/api/v1' });\n}\n",
        ),
        (
            "src/server/routes/v1/index.ts",
            "import { FastifyInstance } from 'fastify';\nimport { registerUserRouter } from './user-router';\nexport const registerV1Routes = async (server: FastifyInstance) => {\n  await server.register(async (r) => {\n    await r.register(registerUserRouter);\n  }, { prefix: '/users' });\n};\n",
        ),
        (
            "src/server/routes/v1/user-router.ts",
            "import { FastifyInstance } from 'fastify';\nimport { verifyAuth, audit } from '../../../auth';\nexport const registerUserRouter = async (server: FastifyInstance) => {\n  server.addHook('preHandler', audit);\n  server.route({\n    method: 'PATCH',\n    url: '/:id/email',\n    onRequest: verifyAuth(),\n    handler: async (req: any) => server.services.user.updateEmail(req.params.id, req.body.email),\n  });\n  server.get('/:id', { onRequest: verifyAuth() }, async (req: any) => server.services.user.getUser(req.params.id));\n};\n",
        ),
    ]);
    let (index, _) = build_index(&root).unwrap();
    let mut got: Vec<String> = index.flows.iter().map(|f| format!("{} {}", f.method, f.path)).collect();
    got.sort();
    assert_eq!(got, ["GET /api/v1/users/:id", "PATCH /api/v1/users/:id/email"], "{got:?}");

    let patch = index.flows.iter().find(|f| f.method == "PATCH").unwrap();
    let names: Vec<(&str, &str)> = patch.steps.iter().map(|s| (s.role.as_str(), index.nodes[&s.id].name.as_str())).collect();
    let has = |role: &str, name: &str| names.iter().any(|(r, n)| *r == role && *n == name);
    assert!(has("middleware", "audit"), "addHook: {names:?}");
    assert!(has("middleware", "verifyAuth"), "onRequest: {names:?}");
    assert!(names.iter().any(|(r, _)| *r == "handler"), "{names:?}");
    // server.services.user.updateEmail -> the factory's inner function -> its helper
    assert!(has("call", "updateEmail") && has("call", "isValidEmail"), "{names:?}");
    let _ = std::fs::remove_dir_all(&root);
}
