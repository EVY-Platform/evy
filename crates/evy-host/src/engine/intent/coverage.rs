//! What the owner's request covers of an operation: the extracted candidates matched against its
//! verified facts, by names and kinds, never by the model's say.

use std::collections::BTreeSet;

use crate::engine::intent::contract::{INTENT, Term};
use crate::engine::intent::{Candidate, Candidates};
use crate::engine::policy::table::{EffectKind, Kind, PERMISSIONS};
use crate::engine::policy::{Coverage, Operation, Route, TaskSource};

fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|word| !word.is_empty() && !PERMISSIONS.intent.ignored_words.contains(word))
        .collect()
}

/// Whether `target` (as words) refers to something called `name`: one is the other, said more
/// or less specifically ("Figma" and "Figma account").
fn refers_to(target: &BTreeSet<String>, name: &str) -> bool {
    let name = words(name);
    !target.is_empty() && !name.is_empty() && (target.is_subset(&name) || name.is_subset(target))
}

/// [`refers_to`], or: once the words that only say what kind of thing the resource is (`kind`,
/// the words of its verified nature: "email" and "draft" for an `email_draft`) are set aside on
/// both sides, every remaining word of the target is in the name. "Email to Alice" then names
/// the draft "Draft to Alice: Flight", while "email" alone still names nothing, "email to Bob"
/// still names another draft, and a target that says more than the name ("Alice's reply about
/// the flight" against "flight draft") is not that draft.
fn refers_to_kind(target: &BTreeSet<String>, name: &str, kind: &BTreeSet<String>) -> bool {
    let specific =
        |set: &BTreeSet<String>| -> BTreeSet<String> { set.difference(kind).cloned().collect() };
    let (target_words, name_words) = (specific(target), specific(&words(name)));
    refers_to(target, name)
        || (!target_words.is_empty()
            && !name_words.is_empty()
            && target_words.is_subset(&name_words))
}

/// The addresses `target` gives in full.
fn addresses(target: &str) -> impl Iterator<Item = &str> {
    (target.split_whitespace())
        // Not every mark: `_home@gmail.com` is another account than `home@gmail.com`.
        .map(|word| word.trim_matches(|c| "\"'<>()[],;:.!?".contains(c)))
        .filter(|word| word.contains('@'))
}

/// Whether a request's `target` names the account `address`: only in full, as another account may have
/// the same words in its address. "Gmail" is not `home@gmail.com`.
fn says_address(target: &str, address: &str) -> bool {
    addresses(target).any(|word| word.eq_ignore_ascii_case(address))
}

/// Whose address a target gives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Whose {
    /// That of the account the operation is in, perhaps among others.
    ThisAccount,
    /// Only those of my other accounts.
    OtherAccount,
    /// Somebody's, such as the sender of an email.
    Someone,
}

/// Whose address `target` gives, for an operation in an account.
fn whose(op: &Operation, target: &str) -> Option<Whose> {
    let account = op.account()?;
    addresses(target).next()?;
    let others = &op.resource().beside.accounts;
    Some(if says_address(target, account) {
        Whose::ThisAccount
    } else if addresses(target).all(|one| others.iter().any(|o| o.eq_ignore_ascii_case(one))) {
        Whose::OtherAccount
    } else {
        Whose::Someone
    })
}

fn says_any(target: &BTreeSet<String>, names: &[String]) -> bool {
    names
        .iter()
        .any(|name| target.contains(&name.to_lowercase()))
}

/// Whether a request's `target` is about something else in my accounts, whatever else its words fit:
/// "my email in work@gmail.com" is not in home@gmail.com, and "the calendar in home@gmail.com" is not
/// the email there.
fn elsewhere(op: &Operation, target: &str) -> bool {
    let beside = &op.resource().beside;
    let plain: Vec<&str> = (target.split_whitespace())
        .filter(|word| !word.contains('@'))
        .collect();
    let plain = words(&plain.join(" "));
    whose(op, target).is_some_and(|whose| whose != Whose::ThisAccount)
        || (says_any(&plain, &beside.services) && !says_any(&plain, &beside.service))
}

/// Whether an exclusion's `target` shares a word with `name` that tells one resource from another:
/// neither one of its `kind` nor one of the contract's undistinguishing words. "Pro licence" then
/// means the page of "Sketchpad Pro". Only exclusions may match so loosely: a request would grant.
fn shares_a_name(target: &BTreeSet<String>, name: &str, kind: &BTreeSet<String>) -> bool {
    let common = &INTENT.matching.undistinguishing_words;
    (target.intersection(&words(name))).any(|word| !kind.contains(word) && !common.contains(word))
}

/// Whether an exclusion's `target` names only a sort of thing ("the room"). It then means the one
/// at hand, unless the owner also asks for `effect` on something: which one is refused is unclear.
fn means_the_one_at_hand(
    target: &BTreeSet<String>,
    kind: &BTreeSet<String>,
    effect: EffectKind,
    requests: &[Candidate],
) -> bool {
    let common = &INTENT.matching.undistinguishing_words;
    let asked = |request: &Candidate| {
        (PERMISSIONS.intent.operations)
            .get(request.operation.trim().to_lowercase().as_str())
            .is_none_or(|effects| effects.contains(&effect))
    };
    !target.is_empty()
        && target
            .iter()
            .all(|word| kind.contains(word) || common.contains(word))
        && !requests.iter().any(asked)
}

/// Only exclusions may match an adapter-verified path. Never turn a fuzzy filename into
/// positive authority. A bare name can refer to any matching file in the workspace.
fn excluded_file(op: &Operation, target: &str) -> Option<bool> {
    use std::path::{Component, Path, PathBuf};
    if op.route() != Route::File || !op.resource().names.is_empty() {
        return None;
    }
    let document = op.resource().document.as_deref()?.to_lowercase();
    let path = Path::new(&document);
    let target = target.trim().to_lowercase();
    if !path.is_absolute()
        || target.is_empty()
        || (target.contains(char::is_whitespace)
            && !target.contains(['/', '.'])
            && !path.ends_with(&target))
    {
        return None;
    }
    let mut named = PathBuf::new();
    for part in Path::new(&target).components() {
        match part {
            Component::ParentDir if !named.pop() => return Some(true),
            Component::CurDir | Component::ParentDir => (),
            _ => named.push(part),
        }
    }
    if named.is_absolute() {
        return Some(path.starts_with(&named));
    }
    // Treat a folder or a stem without an extension as potentially naming the file.
    // Distinguish different suffixes and directories when the owner supplied them.
    Some(
        path.ancestors().any(|p| p.ends_with(&named))
            || (named.extension().is_none() && path.with_extension("").ends_with(&named)),
    )
}

/// Which requests of a new reading are the ones `spent` in an earlier one. The model may word a
/// request differently each time, so sharing the evidence or the target is enough: a new request
/// taken for a spent one costs the owner a question, and the reverse would allow a step twice.
pub(crate) fn spent_in(candidates: &Candidates, spent: &[Candidate]) -> BTreeSet<usize> {
    let same = |new: &Candidate, old: &Candidate| {
        let (said, before) = (new.evidence.trim(), old.evidence.trim());
        new.kind == old.kind
            && (said.contains(before)
                || before.contains(said)
                || refers_to(&words(&new.target), &old.target))
    };
    (candidates.requests.iter().enumerate())
        .filter(|(_, new)| spent.iter().any(|old| same(new, old)))
        .map(|(at, _)| at)
        .collect()
}

/// Which kinds of `op` the owner's current instruction covers, from the extractor's
/// `candidates` and the authenticated `message` they were extracted from.
///
/// A quote is never enough. The candidate's verb must mean the operation's verified effect and
/// its target must name the operation's verified resource, by a name the integration vouches
/// for. A request never covers a payment, because nothing in it pins the exact terms. A request to
/// amend, edit or file a document also covers reading it, and an access request never covers an
/// action. A request whose words the extractor lists as withdrawn covers nothing, and open choices
/// or a condition on an action the host cannot check cover nothing. An exclusion or correction
/// prohibits, also when its target names someone the operation reaches, when it only shares a
/// distinguishing word with a vouched name, or when it
/// names only a sort of thing and no request asks for the same effect. A workspace file a hook asks
/// about has a resolved path and no vouched name, so an exclusion prohibits it when the target is
/// that exact relative path, absolute path or basename, and when the name might be that file. A
/// different concrete file is not this operation. Path wording never covers a request. Invalid
/// candidates and scheduled runs cover nothing. The requests whose index is in `spent` were already
/// used for another operation and are skipped.
pub(crate) fn match_intent(
    candidates: &Candidates,
    message: &str,
    op: &Operation,
    spent: &BTreeSet<usize>,
) -> Coverage {
    let mut coverage = Coverage::none(op);
    if op.source() != TaskSource::Interactive || candidates.validate(message).is_err() {
        return coverage;
    }
    let rules = &PERMISSIONS.intent;
    let effect = op.effect().kind();
    let means = |verb: &str| rules.operations.get(verb.trim().to_lowercase().as_str());
    // Words naming the verified kind of resource, which say nothing about which one it is.
    let kind = (op.resource().nature.as_deref())
        .filter(|nature| PERMISSIONS.resources.contains_key(*nature))
        .map_or_default(words);
    // Vouched names only. A path is not a name: fuzzy path words must not grant.
    let this = |target: &BTreeSet<String>| {
        (op.resource().names.iter()).any(|name| refers_to_kind(target, name, &kind))
    };

    let beside = &op.resource().beside;

    for exclusion in &candidates.exclusions {
        let verb = means(&exclusion.operation);
        let target = words(&exclusion.target);
        // An unknown verb or effect may be this one.
        let applies =
            effect == EffectKind::Unknown || verb.is_none_or(|effects| effects.contains(&effect));
        if !applies {
            continue;
        }
        let alike = verb.is_some_and(|effects| effects.contains(&effect))
            && !op.resource().names.is_empty()
            && ((op.resource().names.iter()).any(|name| shares_a_name(&target, name, &kind))
                || means_the_one_at_hand(&target, &kind, effect, &candidates.requests));
        let reached = (op.destination().identity())
            .is_some_and(|all| all.split(", ").any(|one| refers_to(&target, one)));
        let whose = whose(op, &exclusion.target);
        if whose == Some(Whose::OtherAccount) && !reached {
            // It may still mean what that account sent to this one.
            coverage.mismatch = true;
            continue;
        }
        let from_someone = whose == Some(Whose::Someone) && says_any(&target, &beside.service);
        let named = this(&target)
            || alike
            || reached
            || from_someone
            || (target.is_empty() && verb.is_some());
        let file = excluded_file(op, &exclusion.target);
        if !named && file == Some(false) {
            // A different concrete file. Later exclusions can still name this one.
            continue;
        }
        if named || file == Some(true) {
            coverage.prohibited = true;
            return coverage;
        }
        // It may concern this operation: that is unclear, so nothing is covered.
        coverage.mismatch = true;
    }

    if !candidates.unresolved.is_empty() {
        return coverage;
    }
    // A request in words the extractor itself says the owner took back covers nothing.
    let withdrawn = |evidence: &str| {
        let evidence = evidence.trim();
        (candidates.withdrawn.iter().map(|w| w.trim()))
            .any(|w| !w.is_empty() && (w.contains(evidence) || evidence.contains(w)))
    };
    let remaining = (candidates.requests.iter().enumerate())
        .filter(|(at, request)| !spent.contains(at) && !withdrawn(&request.evidence));
    for (at, request) in remaining {
        let Some(effects) = means(&request.operation) else {
            continue;
        };
        // An edit in an account needs no more than access, so asking to read there is not enough.
        let access = op.account().is_none() || effect != EffectKind::Edit;
        let fits = effects.contains(&effect)
            || (request.kind == Kind::Access && access && effects.contains(&rules.access_effect));
        // Amending, editing or filing the owner's document reads it: that covers access to the
        // document, never another action on it.
        let verb = request.operation.trim().to_lowercase();
        let reads = request.kind == Kind::Action
            && rules.reading_verbs.contains(&verb)
            && (access || effects.contains(&effect));
        let target = words(&request.target);
        let named = (op.resource().names.iter()).any(|name| {
            let is_address = name.contains('@') && !name.contains(char::is_whitespace);
            if is_address {
                says_address(&request.target, name)
            } else {
                refers_to_kind(&target, name, &kind)
            }
        });
        if !(fits || reads) || !named || elsewhere(op, &request.target) {
            continue;
        }
        if reads {
            coverage.kinds.insert(Kind::Access);
            coverage.requests.push((Kind::Access, at));
        }
        if !fits {
            continue;
        }
        // Nothing in a request pins the terms of a payment.
        if request.kind == Kind::Action && effect == EffectKind::Pay {
            continue;
        }
        coverage.kinds.insert(request.kind);
        coverage.requests.push((request.kind, at));
    }
    if coverage.kinds.contains(&Kind::Action)
        // The other terms are payment conditions, which say nothing about what pays nothing.
        && candidates.constraints.iter().any(|c| c.term == Term::Other)
    {
        coverage.mismatch = true;
    }
    if coverage.mismatch {
        coverage.kinds.clear();
        coverage.requests.clear();
    }
    coverage
}
