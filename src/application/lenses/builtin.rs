//! A user or a project overrides a built-in review lens by saving a lens of the same name.
use super::{Lens, Scope};

pub const CONCURRENCY: &str = "concurrency";
pub const SECURITY: &str = "security";
pub const SIMPLICITY: &str = "simplicity";
pub const ARCHITECTURE: &str = "architecture";
pub const CLEAN_CODE: &str = "clean-code";
pub const LIBRARIES: &str = "libraries";
pub const TEST_QUALITY: &str = "test-quality";

/// The lenses a new project's tasks select until the owner changes the project defaults.
pub const NEW_PROJECT_DEFAULTS: [&str; 1] = [ARCHITECTURE];

const TASK_BLOCK: &str =
    "\nTask: {{title}}\nGoal: {{goal}}\nCriteria:\n{{criteria}}\nContext:\n{{context}}";

const BAR_HEAD: &str = "Review the Review scope once through this lens alone and leave every other concern to the other reviews. Report only a defect you can reach: name the file:line, the concrete trigger, the consequence and ";
/// The correction every lens but the design lenses may ask for.
const PROPORTIONATE: &str = "the smallest proportionate correction, never a redesign.";
/// What the design lenses (architecture and simplicity) may ask for: the final judge turns a wrong design decision into a redirect plan for the worker.
const REDESIGN: &str = "the correction. When the defect is a wrong design decision, the correction may be a redesign or the removal of a whole responsibility: name the decision, what it costs to keep and the replacement approach.";
const BAR_TAIL: &str = " Before answering, drop each finding you cannot trace from a real trigger to a real consequence in the current code. Mark a finding critical only when that consequence harms correctness, behavior, safety or data, performance, or long-term maintenance; record anything weaker as minor. Report all substantiated blockers together. Find no critical defect, and the review passes.";

const CONCURRENCY_TEXT: &str = "Specialist review through the concurrency lens: shared state and ordering. Look at what the change lets run at the same time: threads, async tasks, processes, signal handlers, database transactions and files or sockets that several actors touch. Check shared mutable state and its synchronization, lock scope and ordering (including locks held across blocking calls or I/O), check-then-act and read-modify-write gaps, operations that must be atomic but are not, lost wakeups, deadlock and starvation, cancellation, shutdown and cleanup of what was started, ordering assumptions about events, and retries that are not safe to repeat. For a race or deadlock, write out the interleaving step by step; a hazard you cannot interleave is not a finding.";
const SECURITY_TEXT: &str = "Specialist review through the security lens: trust boundaries. Look at where the change meets input or privileges it does not control: command-line, environment, files, network, database and model output. Check validation at those boundaries, injection into shells, SQL, paths and templates, path traversal and symlink following, authentication and authorization decisions, secrets in code, logs, argv or temporary files, file and process permissions, sandbox and isolation guarantees, unsafe deserialization, resource exhaustion by untrusted input, and new dependencies or privileges. For each finding, state who controls the input, what they can make happen and what it costs; a weakness no untrusted actor can reach is not a finding.";
const SIMPLICITY_TEXT: &str = "Specialist review through the simplicity lens examines the scope and design of the solution. \
    Look for unrequested capabilities exposed to callers, settings for variation the task never needs, and layers built for hypothetical uses. \
    A finding names the capability or design layer the task can do without, what it costs to carry, and how to remove it while preserving required behavior; it may require removing an unrequested responsibility entirely. \
    Leave readability and upkeep of the implementation to clean-code, library substitution to libraries, and test value and cost to test-quality.";
const ARCHITECTURE_TEXT: &str = "Specialist review through the architecture lens judges the design of the change as a whole. \
    Look for the smallest design that meets the criteria: which existing tool or component of the project, the language or its platform already owns each behaviour the change adds, what should be deleted, and whether the change duplicates platform or library behaviour without a concrete reason. \
    A finding may require a redesign. It names the wrong decision with file:line, what keeping it costs, and the replacement approach: which existing component owns the behaviour, what to drop and how to prove the replacement. \
    Never ask for speculative extensibility, hypothetical future uses or style preferences. \
    Leave naming and readability to clean-code, a specific library API swap to libraries, and test value and cost to test-quality.";
const CLEAN_CODE_TEXT: &str = "Specialist review through the clean-code lens examines how the required behavior is implemented. \
    Look for unclear names, functions doing more than one job, dead code and unreachable arms, needless branches, rules or literals that must change together, and comments that contradict the code. \
    Name the file:line and what a maintainer would misunderstand, edit incorrectly or have to change in more than one place. \
    For dead code or unreachable arms, show why they cannot run and what a maintainer would wrongly infer or edit. \
    For a needless branch, show why it adds no behavior and what makes the extra path misleading or costly to maintain. \
    Dead code, duplication and needless branches are findings even when behavior is correct today. \
    Leave unnecessary capabilities and speculative design layers to simplicity, the design of the whole change to architecture, library substitution to libraries, and test value and cost to test-quality.";
const LIBRARIES_TEXT: &str = "Specialist review through the libraries lens looks for reuse of mature library APIs and reliance on unmaintained dependencies. \
    Examine handwritten code in the change and dependencies it adds or relies on, using the project's manifests, lockfiles, dependency policies and available upstream evidence. \
    For a proposed swap, name the maintained library and exact API, the code it replaces, and the cost in integration work, behavior changes and any new dependency burden. \
    Look first in the project's existing dependencies and the language's standard library. \
    Propose a library only when maintenance is supported by evidence and the project's licence and source policy allows it where present, including any applicable deny.toml. \
    For an unmaintained dependency, cite the evidence and name the library and API the changed code relies on. \
    Suggest a replacement only if it meets the same conditions. Never ask to install anything on the machine. \
    Leave internal duplication to clean-code, speculative design to simplicity, and exploitable dependency weaknesses to security.";
const TEST_QUALITY_TEXT: &str = "Specialist review through the test-quality lens examines what each test proves and what it costs. \
    Look for tests that cannot fail when the behavior breaks, repeat proof another test already provides, assert implementation details, or rely on sleeps and timing margins. \
    Judge assertions by the observable behavior they prove. For a speed finding, name the cause, such as a sleep, a real process, or a full terminal run where a function call would prove the behavior. \
    For removal, merging or moving a test, name the existing test or specific replacement test that will still prove the behavior and explain which cases and assertions it retains. \
    Keep any distinct proof of integration, inputs, boundaries or failures. Never propose lowering effective coverage. \
    Leave readability of the product implementation to clean-code and library reuse in that implementation to libraries.";

/// A built-in lens. Only the design lenses may require a redesign; the others keep proportionate corrections.
fn lens(name: &str, description: &str, text: &str) -> Lens {
    let correction = if name == SIMPLICITY || name == ARCHITECTURE {
        REDESIGN
    } else {
        PROPORTIONATE
    };
    Lens {
        name: name.into(),
        description: description.into(),
        instructions: format!("{text} {BAR_HEAD}{correction}{BAR_TAIL}{TASK_BLOCK}"),
        scope: Scope::BuiltIn,
    }
}

/// The built-in lenses, in the order lists show them.
pub fn all() -> Vec<Lens> {
    vec![
        lens(
            CONCURRENCY,
            "Races, locking, atomicity, cancellation and cleanup, each with a concrete interleaving.",
            CONCURRENCY_TEXT,
        ),
        lens(
            SECURITY,
            "Trust boundaries, injection, permissions and secrets, each with a reachable abuse.",
            SECURITY_TEXT,
        ),
        lens(
            SIMPLICITY,
            "Unrequested capabilities and speculative design layers, each with its maintenance cost.",
            SIMPLICITY_TEXT,
        ),
        lens(
            ARCHITECTURE,
            "Wrong design decisions, duplicated tool or platform behaviour and what to delete, with the replacement.",
            ARCHITECTURE_TEXT,
        ),
        lens(
            CLEAN_CODE,
            "Misleading code, dead paths and repeated rules, each with its maintenance cost.",
            CLEAN_CODE_TEXT,
        ),
        lens(
            LIBRARIES,
            "Maintained library APIs that replace handwritten code, and unmaintained dependencies.",
            LIBRARIES_TEXT,
        ),
        lens(
            TEST_QUALITY,
            "Tests that add little proof or cost too much, with effective coverage preserved.",
            TEST_QUALITY_TEXT,
        ),
    ]
}

pub fn named(name: &str) -> Option<Lens> {
    all()
        .into_iter()
        .find(|l| l.name.eq_ignore_ascii_case(name))
}
