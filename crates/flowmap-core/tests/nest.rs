//! NestJS: decorator routes, guards, DTOs, constructor injection, and baseUrl-style
//! imports (the controller imports `src/auth/...`; aliases are learned, no tsconfig).

use flowmap_core::build::build_index;
use flowmap_core::query::{QueryOptions, run_query};
use std::path::Path;

fn steps(index: &flowmap_core::model::FeatureIndex, id: &str) -> Vec<(String, String)> {
    let f = index.flows.iter().find(|f| f.id == id).unwrap_or_else(|| panic!("no flow {id}: {:?}", index.flows.iter().map(|f| &f.id).collect::<Vec<_>>()));
    f.steps.iter().map(|s| (s.role.clone(), index.nodes[&s.id].name.clone())).collect()
}

#[test]
fn nest_fixture() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/nest-app");
    let (index, _) = build_index(&root).unwrap();

    let routes: Vec<(String, String, String)> = index.flows.iter().map(|f| (f.id.clone(), f.method.clone(), f.path.clone())).collect();
    for want in [("users.register", "POST", "/api/users"), ("users.getProfile", "GET", "/api/users/:id"), ("users.updateProfile", "PATCH", "/api/users/:id")] {
        assert!(routes.iter().any(|r| (r.0.as_str(), r.1.as_str(), r.2.as_str()) == want), "{want:?} not in {routes:?}");
    }

    // guard (class -> canActivate), custom decorator, DTO, handler, then DI calls down to the repository
    let s = steps(&index, "users.updateProfile");
    let pos = |name: &str| s.iter().position(|(_, n)| n == name).unwrap_or_else(|| panic!("{name} not in {s:?}"));
    assert_eq!(s[pos("JwtAuthGuard.canActivate")].0, "middleware");
    assert_eq!(s[pos("Roles")].0, "middleware");
    assert_eq!(s[pos("UpdateUserDto")].0, "arg");
    assert_eq!(s[pos("UsersController.updateProfile")].0, "handler");
    assert!(pos("JwtAuthGuard.canActivate") < pos("UpdateUserDto") && pos("UpdateUserDto") < pos("UsersController.updateProfile"));
    assert!(pos("UsersController.updateProfile") < pos("UsersService.updateProfile") && pos("UsersService.updateProfile") < pos("UsersRepository.update"));

    // the DTO is a node with the validation concern, and the top edit point for a validation task
    let dto = index.nodes.values().find(|n| n.name == "CreateUserDto").unwrap();
    assert_eq!((dto.kind.as_str(), dto.layer.as_str()), ("class", "validation"));
    assert!(dto.concerns.contains(&"validation".to_string()));
    let r = run_query(&index, "fix the user email validation", QueryOptions { top_flows: 3, top_nodes: 8, ranker: "hybrid" });
    assert_eq!(r.hotspots.first().map(|e| e.node.name.as_str()), Some("CreateUserDto"));
}
