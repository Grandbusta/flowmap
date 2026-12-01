//! What counts as an Express route: registrations on an app/router, not HTTP client
//! calls or routes that tests register.

use flowmap_core::build::build_index;
use std::path::PathBuf;

fn project(files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("flowmap-express-routes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (rel, text) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    root
}

#[test]
fn routes_need_an_app_or_router() {
    let root = project(&[
        ("src/handlers.ts", "export function listUsers(req: any, res: any) { res.json([]); }\nexport function health(req: any, res: any) { res.send('ok'); }\n"),
        // created router, exported and extended in another file
        ("src/routes/users.ts", "import { Router } from 'express';\nimport { listUsers } from '../handlers';\nexport const usersRouter = Router();\nusersRouter.get('/users', listUsers);\n"),
        ("src/routes/extra.ts", "import { usersRouter } from './users';\nimport { listUsers } from '../handlers';\nusersRouter.post('/users/import', listUsers);\n"),
        // typed parameter
        ("src/setup.ts", "import type { Express } from 'express';\nimport { health } from './handlers';\nexport function mount(server: Express) { server.get('/health', health); }\n"),
        // untyped, router-like name, inline (req, res)
        ("src/legacy.js", "export default function (app) { app.get('/legacy', (req, res) => res.send('x')); }\n"),
        // HTTP client calls: not routes
        ("src/client.ts", "import axios from 'axios';\nconst api = axios.create();\nexport async function load() { await api.get('/users', { params: { q: 1 } }); await api.post('/users', { name: 'a' }); }\n"),
        // a route a test registers: not an entry point
        ("src/app.test.ts", "import express from 'express';\nconst app = express();\napp.post('/post-me', (req, res) => res.send('ok'));\n"),
    ]);
    let (index, _) = build_index(&root).unwrap();
    let mut got: Vec<String> = index.flows.iter().map(|f| format!("{} {}", f.method, f.path)).collect();
    got.sort();
    assert_eq!(got, ["GET /health", "GET /legacy", "GET /users", "POST /users/import"]);
    let _ = std::fs::remove_dir_all(&root);
}
