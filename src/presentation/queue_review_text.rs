use crate::application::{queue_review::Review, visible_controls};
use std::fmt::Write;

pub(crate) const STALE: &str =
    "Queue changed since this snapshot. Review again before using the recommendations.";

pub(crate) fn review(review: &Review) -> String {
    let queue = review
        .reviewed_queue
        .iter()
        .map(|task| format!("#{} v{}", task.id, task.version))
        .collect::<Vec<_>>();
    let mut text = format!(
        "Snapshot {}\nPlanning model {}/{}\nReviewed order · {}\n\n{}\n",
        review.snapshot,
        review.model.provider,
        review.model.model,
        queue.join(" → "),
        review.proposal.summary.trim(),
    );
    if review.stale {
        writeln!(text, "\n{STALE}").unwrap();
        if !review.proposal.draft_decisions.is_empty() {
            writeln!(text, "Drafts were left unchanged.").unwrap();
        }
    }
    for draft in &review.prepared_drafts {
        writeln!(
            text,
            "\n#{} revision {} · {}\n{}",
            draft.task_id,
            draft.revision,
            draft.preparation.label(),
            draft.preparation.reason,
        )
        .unwrap();
    }
    if let Some(order) = &review.proposal.draft_order
        && !review.stale
    {
        writeln!(
            text,
            "\nDraft order · {}\n{}",
            task_ids(&order.task_ids, " → "),
            order.reason.trim(),
        )
        .unwrap();
    }
    for reversal in &review.reversals {
        let filed = match (reversal.filed, reversal.queued) {
            (Some(id), _) => format!("Filed draft #{id} to reconcile it"),
            (None, Some(id)) => format!("Already queued as #{id}"),
            (None, None) => "Not filed: the problem is not stated in one line".into(),
        };
        writeln!(
            text,
            "\nCommit {} · {}\nContradicts an earlier decision: {}\n{}\n{filed}",
            reversal.commit, reversal.subject, reversal.problem, reversal.impact,
        )
        .unwrap();
    }
    for finding in &review.proposal.findings {
        writeln!(
            text,
            "\n{} · {}\nRecommendation · {}",
            task_ids(&finding.task_ids, ", "),
            finding.description.trim(),
            finding.recommendation.trim(),
        )
        .unwrap();
    }
    if let Some(order) = &review.proposal.proposed_order {
        writeln!(
            text,
            "\nProposed order · {}\n{}",
            task_ids(&order.task_ids, " → "),
            order.reason.trim(),
        )
        .unwrap();
    }
    for (index, question) in review.proposal.questions.iter().enumerate() {
        let topic = review
            .discussion
            .get(index)
            .map_or_else(String::new, |receipt| {
                format!(" · Discussion topic #{}", receipt.topic_id)
            });
        writeln!(
            text,
            "\nOwner question · #{} revision {}{topic}\n{}",
            question.task_id,
            question.revision,
            question.question.trim(),
        )
        .unwrap();
    }
    if review.stale && !review.proposal.questions.is_empty() {
        writeln!(
            text,
            "\nQuestions from this snapshot were withheld from task discussions."
        )
        .unwrap();
    }
    visible_controls(&text)
}

fn task_ids(ids: &[i64], separator: &str) -> String {
    ids.iter()
        .map(|id| format!("#{id}"))
        .collect::<Vec<_>>()
        .join(separator)
}
