//! Next.js (route handlers, Pages API, server actions, middleware), Hono and Koa.

use flowmap_core::build::build_index;
use flowmap_core::model::FeatureIndex;
use std::path::PathBuf;

fn project(tag: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("flowmap-fw-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (rel, text) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    root
}

/// "METHOD /path -> handler: step, step, ..."
fn flows(index: &FeatureIndex) -> Vec<String> {
    let mut out: Vec<String> = index
        .flows
        .iter()
        .map(|f| {
            let steps: Vec<&str> = f.steps.iter().map(|s| index.nodes[&s.id].name.as_str()).collect();
            format!("{} {} -> {}", f.method, f.path, steps.join(", "))
        })
        .collect();
    out.sort();
    out
}

#[test]
fn nextjs() {
    let root = project(
        "next",
        &[
            ("lib/users.ts", "export async function updateEmail(id: string, email: string) { return { id, email }; }\nexport async function listUsers() { return []; }\n"),
            ("lib/auth.ts", "export const withAuth = (h: any) => async (req: Request, ctx: any) => h(req, ctx);\n"),
            // App Router: function export and a wrapped const export; route group and dynamic segment
            (
                "app/(api)/api/users/[id]/route.ts",
                "import { updateEmail } from '@/lib/users';\nimport { withAuth } from '@/lib/auth';\nexport const runtime = 'edge';\nexport async function GET(req: Request) { return Response.json({}); }\nexport const PATCH = withAuth(async (req: Request, { params }: any) => {\n  const body = await req.json();\n  return Response.json(await updateEmail(params.id, body.email));\n});\n",
            ),
            // Pages Router API: methods from req.method checks; index file
            (
                "pages/api/users/index.ts",
                "import { listUsers } from '../../../lib/users';\nexport default async function handler(req: any, res: any) {\n  if (req.method === 'GET') return res.json(await listUsers());\n  if (req.method === 'POST') return res.status(201).end();\n  res.status(405).end();\n}\n",
            ),
            // server actions
            (
                "app/settings/actions.ts",
                "'use server';\nimport { updateEmail } from '@/lib/users';\nexport async function saveEmail(form: FormData) { return updateEmail('me', String(form.get('email'))); }\nexport const MAX = 3;\n",
            ),
            // middleware with a plain matcher
            ("middleware.ts", "export function middleware(req: Request) { return undefined; }\nexport const config = { matcher: ['/api/:path*'] };\n"),
            // tsconfig paths with a comment and a trailing comma, as real ones have
            ("tsconfig.json", "{\n  // aliases\n  \"compilerOptions\": { \"paths\": { \"@/*\": [\"./*\"], }, },\n}\n"),
        ],
    );
    let (index, _) = build_index(&root).unwrap();
    assert_eq!(
        flows(&index),
        [
            "ACTION /saveEmail -> saveEmail, updateEmail",
            "GET /api/users -> middleware, handler, listUsers",
            "GET /api/users/:id -> middleware, GET",
            // the wrapper is dropped for the function it wraps, as with Express's asyncHandler(fn)
            "PATCH /api/users/:id -> middleware, PATCH /api/users/:id@L5, updateEmail",
            "POST /api/users -> middleware, handler, listUsers",
        ]
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn hono_and_koa() {
    let root = project(
        "hono-koa",
        &[
            ("src/services/posts.ts", "export async function createPost(title: string) { return { title }; }\n"),
            // Hono: sub-app mounted with app.route, basePath, single-argument handlers
            (
                "src/hono/posts.ts",
                "import { Hono } from 'hono';\nimport { createPost } from '../services/posts';\nexport const posts = new Hono();\nposts.post('/', async (c) => c.json(await createPost('x')));\n",
            ),
            ("src/hono/app.ts", "import { Hono } from 'hono';\nimport { posts } from './posts';\nconst app = new Hono().basePath('/api');\napp.route('/posts', posts);\nexport default app;\n"),
            // Koa: router with its own prefix, nested with use(...routes())
            (
                "src/koa/comments.ts",
                "import Router from '@koa/router';\nimport { createPost } from '../services/posts';\nexport const comments = new Router({ prefix: '/comments' });\ncomments.get('/:id', async (ctx) => { ctx.body = await createPost('c'); });\n",
            ),
            ("src/koa/app.ts", "import Router from '@koa/router';\nimport { comments } from './comments';\nconst api = new Router({ prefix: '/v2' });\napi.use('/blog', comments.routes());\n"),
        ],
    );
    let (index, _) = build_index(&root).unwrap();
    let got = flows(&index);
    assert!(got.iter().any(|f| f.starts_with("POST /api/posts -> ") && f.ends_with("createPost")), "{got:?}");
    assert!(got.iter().any(|f| f.starts_with("GET /v2/blog/comments/:id -> ") && f.ends_with("createPost")), "{got:?}");
    assert_eq!(got.len(), 2, "{got:?}");
    let _ = std::fs::remove_dir_all(&root);
}
