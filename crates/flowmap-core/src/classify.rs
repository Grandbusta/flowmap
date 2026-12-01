//! Layer from name/path, concerns from body text.

use regex::Regex;
use std::sync::OnceLock;

struct Rules {
    name: Vec<(&'static str, Regex)>,
    path: Vec<(&'static str, Regex)>,
    concerns: Vec<(&'static str, Regex)>,
}

fn rules() -> &'static Rules {
    static R: OnceLock<Rules> = OnceLock::new();
    R.get_or_init(|| {
        let r = |s: &str| Regex::new(s).unwrap();
        Rules {
            name: vec![
                ("controller", r(r"Controller\b")),
                ("service", r(r"Service\b")),
                ("data", r(r"(Repository|Repo|Dao|Model|Entity)\b")),
                ("validation", r(r"(Schema|Dto|Validator)\b")),
                ("middleware", r(r"(Middleware|Guard|Interceptor|Pipe)\b")),
            ],
            path: vec![
                ("route", r(r"(?i)(^|[/.])(routes?|routers?|endpoints?)([/.]|$)")),
                ("middleware", r(r"(?i)(^|[/.])(middlewares?|guards?|interceptors?)([/.]|$)")),
                ("controller", r(r"(?i)(^|[/.])(controllers?|handlers?|resolvers?)([/.]|$)")),
                ("validation", r(r"(?i)(^|[/.])(dtos?|schemas?|validators?|validations?)([/.]|$)")),
                ("service", r(r"(?i)(^|[/.])(services?|use-?cases?|domain)([/.]|$)")),
                ("data", r(r"(?i)(^|[/.])(repositor(y|ies)|repos?|dao|models?|db|database|prisma|entities|entity)([/.]|$)")),
                ("util", r(r"(?i)(^|[/.])(utils?|lib|helpers?|common|shared)([/.]|$)")),
            ],
            concerns: vec![
                ("validation", r(r"@(Is[A-Z]\w*|Matches|Length|MinLength|MaxLength|Min|Max|ValidateNested)\(|\b(isValid\w*|validate\w*|ValidationError|schema\.parse|\.parse\(|\.safeParse\(|assert\w*)\b|/\^?[^/\n]{3,}/[gimsuy]*\.test\(|\.test\(")),
                ("auth", r(r"\b(auth\w*|[Tt]oken|jwt|verifyToken|permission\w*|role|session|Unauthorized|Forbidden)\b")),
                ("persistence", r(r"\b(db\.|query\(|prisma\.|knex|\.save\(|\.findOne|\.findMany|INSERT\s+INTO|SELECT\s|UPDATE\s+\w+\s+SET|DELETE\s+FROM|this\.repo\b|Repository\b)")),
                ("notification", r(r"(?i)\b(mailer|sendMail|send(Email|Verification|Confirmation|Notification)\w*|notify\w*|sms|push)\b")),
                ("crypto", r(r"\b(hash\w*|bcrypt|createHash|crypto|encrypt\w*|randomBytes|randomToken)\b")),
                ("errors", r(r"\bthrow\s+new\b|res\.status\(4\d\d\)")),
            ],
        }
    })
}

pub fn classify_layer(file: &str, name: &str) -> &'static str {
    let r = rules();
    for (layer, re) in &r.name {
        if re.is_match(name) {
            return layer;
        }
    }
    for (layer, re) in &r.path {
        if re.is_match(file) {
            return layer;
        }
    }
    "other"
}

pub fn detect_concerns(text: &str) -> Vec<String> {
    rules().concerns.iter().filter(|(_, re)| re.is_match(text)).map(|(c, _)| c.to_string()).collect()
}
