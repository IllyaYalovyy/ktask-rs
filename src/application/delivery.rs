//! Durable delivery intent. The runner reconciles remote refs before repeating side effects.
use super::{
    configuration::DeliveryConfig, execution::Run, progress::Phase, workflow::Delivery, *,
};

stored_names! {
    /// How far an attempt's Git delivery has come (`attempt_delivery.stage`).
    pub enum Stage {
        Preparing => "preparing",
        Work => "work",
        Checkpointing => "checkpointing",
        Checkpointed => "checkpointed",
        Integrating => "integrating",
        Verified => "verified",
        Pushed => "pushed",
        PrReady => "pr_ready",
    }
}

impl Stage {
    /// A delivery that starts from its mode: local work needs no remote preparation.
    fn initial(mode: &str) -> Self {
        if mode == "local" {
            Self::Work
        } else {
            Self::Preparing
        }
    }
}

#[derive(Clone, Debug)]
pub struct DeliveryAttempt {
    pub mode: String,
    pub remote: String,
    pub destination_url: String,
    pub base_branch: String,
    pub branch: Option<String>,
    pub stage: Stage,
    pub checkpoint_head: Option<String>,
    pub fetched_base: Option<String>,
    pub pushed_head: Option<String>,
    pub pr_url: Option<String>,
    pub retargeted: bool,
}

stored_names! {
    pub enum PrState {
        Open => "OPEN",
        Merged => "MERGED",
        Closed => "CLOSED",
    }
}

pub(crate) struct PrObservation {
    pub state: PrState,
    pub observed_at_ms: i64,
}

pub(crate) struct HistoryDelivery {
    pub commit: Option<String>,
    pub no_new_commit: bool,
    pub mode: Option<Delivery>,
    pub remote: Option<String>,
    pub destination: Option<String>,
    pub base: Option<String>,
    pub branch: Option<String>,
    pub pushed: Option<String>,
    pub pending_head: Option<String>,
    pub earlier_push: Option<(i64, String)>,
    pub pr_url: Option<String>,
    pub pr_observation: Option<PrObservation>,
}

fn write_pr_observation(
    db: &Connection,
    project: i64,
    url: &str,
    observation: PrObservation,
) -> Result<()> {
    // A late response must not replace a newer observation. A merge cannot be undone.
    db.execute(
        "INSERT INTO pull_request_observations(project_id,url,state,observed_at_ms)
         VALUES (?1,lower(?2),?3,?4)
         ON CONFLICT(project_id,url) DO UPDATE SET state=excluded.state,
             observed_at_ms=excluded.observed_at_ms
         WHERE (pull_request_observations.state<>'MERGED' OR excluded.state='MERGED')
           AND (excluded.observed_at_ms>pull_request_observations.observed_at_ms
                OR (excluded.state='MERGED' AND pull_request_observations.state<>'MERGED'))",
        params![project, url, observation.state, observation.observed_at_ms],
    )?;
    Ok(())
}

/// A stopped attempt's checkpoint intent, before a successor can claim its delivery.
pub struct CheckpointIntent {
    pub attempt: i64,
    pub task: i64,
    pub expected_head: String,
    pub verified_tree: String,
}

impl Service {
    /// Show the closing attempt's receipt and preserve earlier confirmed publication evidence.
    pub(crate) fn history_delivery(&self, task: i64) -> Result<Option<HistoryDelivery>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT coalesce(CASE WHEN a.state='succeeded' THEN a.head_commit END,
                       CASE WHEN d.stage IN (?3,?4,?5,?6,?7)
                            THEN d.checkpoint_head END, d.pushed_head),
                    coalesce(a.state='succeeded' AND a.head_commit IN (a.base_commit,d.fetched_base),0),
                    d.mode,d.remote,d.destination_url,d.base_branch,d.branch,
                    coalesce(d.pushed_head,CASE WHEN d.mode=?8 AND d.stage=?6 AND d.pending_head IS NULL
                                              THEN d.checkpoint_head END),
                    d.pending_head,d.pr_url,o.state,o.observed_at_ms,older.id,previous.pushed_head
             FROM attempts a
             LEFT JOIN attempt_delivery d ON d.attempt_id=a.id
             LEFT JOIN pull_request_observations o ON o.project_id=a.project_id
                  AND o.url=lower(d.pr_url)
             LEFT JOIN attempts older ON older.id=(
                 SELECT b.id FROM attempts b JOIN attempt_delivery p ON p.attempt_id=b.id
                 WHERE b.project_id=a.project_id AND b.task_id=a.task_id AND b.number<a.number
                       AND p.pushed_head IS NOT NULL ORDER BY b.number DESC LIMIT 1
             )
             LEFT JOIN attempt_delivery previous ON previous.attempt_id=older.id
             WHERE a.project_id=?1 AND a.task_id=?2 ORDER BY a.number DESC LIMIT 1",
                params![
                    self.project_id,
                    task,
                    Stage::Checkpointed,
                    Stage::Integrating,
                    Stage::Verified,
                    Stage::Pushed,
                    Stage::PrReady,
                    Delivery::Direct
                ],
                |r| {
                    Ok(HistoryDelivery {
                        commit: r.get(0)?,
                        no_new_commit: r.get(1)?,
                        mode: r.get(2)?,
                        remote: r.get(3)?,
                        destination: r.get(4)?,
                        base: r.get(5)?,
                        branch: r.get(6)?,
                        pushed: r.get(7)?,
                        pending_head: r.get(8)?,
                        pr_url: r.get(9)?,
                        pr_observation: match r.get::<_, Option<PrState>>(10)? {
                            Some(state) => Some(PrObservation {
                                state,
                                observed_at_ms: r.get(11)?,
                            }),
                            None => None,
                        },
                        earlier_push: r.get::<_, Option<i64>>(12)?.zip(r.get(13)?),
                    })
                },
            )
            .optional()?)
    }

    pub(crate) fn observe_history_pr(
        &mut self,
        url: &str,
        observation: PrObservation,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM attempt_delivery d JOIN attempts a ON a.id=d.attempt_id
             WHERE a.project_id=?1 AND lower(d.pr_url)=lower(?2))",
            params![self.project_id,url], |r| r.get(0),
        )?, "The recorded pull request is no longer available")?;
        write_pr_observation(&tx, self.project_id, url, observation)?;
        tx.commit().map_err(Into::into)
    }

    /// Confirm the pending push even if the checkpoint has since changed.
    pub(crate) fn record_direct_push(&self, run: &Run, head: &str) -> Result<()> {
        require(
            self.db.connection().execute(
                "UPDATE attempt_delivery SET pushed_head=?3,pending_head=NULL,pending_tip=NULL
             WHERE attempt_id=?1 AND mode='direct' AND pending_head=?3 AND EXISTS(
                SELECT 1 FROM attempts WHERE id=?1 AND execution_token=?2 AND state='running')",
                params![run.attempt, run.token, head],
            )? == 1,
            "Direct push intent or delivery ownership lost",
        )
    }

    pub(crate) fn record_open_pr(&mut self, run: &Run, url: &str, at: i64) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require(
            tx.execute(
                "UPDATE attempt_delivery SET stage=?3,pr_url=?4
             WHERE attempt_id=?1 AND stage=?5 AND pushed_head=checkpoint_head AND EXISTS(
                SELECT 1 FROM attempts WHERE id=?1 AND execution_token=?2 AND state='running')",
                params![run.attempt, run.token, Stage::PrReady, url, Stage::Pushed],
            )? == 1,
            "Delivery attempt ownership lost",
        )?;
        write_pr_observation(
            &tx,
            self.project_id,
            url,
            PrObservation {
                state: PrState::Open,
                observed_at_ms: at,
            },
        )?;
        tx.commit()?;
        self.delivery_report(run, Stage::PrReady)
    }

    pub fn checkpoint_handoff(&self, task: i64) -> Result<Option<CheckpointIntent>> {
        self.db.connection().query_row(
            "SELECT d.attempt_id,a.task_id,d.checkpoint_head,p.verified_tree FROM attempt_delivery d JOIN attempts a ON a.id=d.attempt_id LEFT JOIN attempt_progress p ON p.attempt_id=a.id WHERE d.attempt_id=(SELECT d2.attempt_id FROM attempt_delivery d2 JOIN attempts a2 ON a2.id=d2.attempt_id WHERE a2.project_id=?1 AND d2.handoff_target=?2 AND d2.handoff_claimed_by IS NULL ORDER BY d2.attempt_id DESC LIMIT 1) AND d.stage=?3",
            params![self.project_id,task,Stage::Checkpointing],
            |r| Ok(CheckpointIntent { attempt:r.get(0)?,task:r.get(1)?,expected_head:r.get(2)?,verified_tree:r.get(3)? }),
        ).optional().map_err(Into::into)
    }

    /// A successor can checkpoint the commit it inherited from an earlier attempt.
    /// Follow only recorded handoff links carrying this exact head; a completed
    /// checkpoint stage in that chain is durable proof that the commit already exists.
    pub fn inherited_checkpoint(&self, attempt: i64, head: &str) -> Result<bool> {
        Ok(self.db.connection().query_row(
            "WITH RECURSIVE chain(id) AS (
                SELECT attempt_id FROM attempt_delivery WHERE handoff_claimed_by=?1 AND checkpoint_head=?2
                UNION ALL
                SELECT d.attempt_id FROM attempt_delivery d JOIN chain c ON d.handoff_claimed_by=c.id
                WHERE d.checkpoint_head=?2 AND d.attempt_id<c.id
            )
            SELECT EXISTS(SELECT 1 FROM attempt_delivery d JOIN chain c ON c.id=d.attempt_id
                WHERE d.checkpoint_head=?2 AND d.stage IN (?3,?4,?5,?6,?7))",
            params![attempt,head,Stage::Checkpointed,Stage::Integrating,Stage::Verified,Stage::Pushed,Stage::PrReady],
            |r| r.get(0),
        )?)
    }

    /// Retire an uncreated intent or acknowledge a verified commit. The old attempt and
    /// its proof remain historical; only a real commit may carry delivery to a successor.
    pub fn resolve_checkpoint_handoff(
        &mut self,
        intent: &CheckpointIntent,
        target_task: i64,
        head: &str,
        committed: bool,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = if committed {
            tx.execute("UPDATE attempt_delivery SET stage=?4,checkpoint_head=?3 WHERE attempt_id=?1 AND stage=?2 AND checkpoint_head=?5 AND handoff_target=?6 AND handoff_claimed_by IS NULL",params![intent.attempt,Stage::Checkpointing,head,Stage::Checkpointed,intent.expected_head,target_task])?
        } else {
            tx.execute("UPDATE attempt_delivery SET stage=?4,checkpoint_head=NULL,handoff_target=CASE WHEN ?5=?6 THEN NULL ELSE handoff_target END,restart_sync=CASE WHEN ?5=?6 THEN 0 ELSE 1 END WHERE attempt_id=?1 AND stage=?2 AND checkpoint_head=?3 AND handoff_target=?5 AND handoff_claimed_by IS NULL",params![intent.attempt,Stage::Checkpointing,intent.expected_head,Stage::Work,target_task,intent.task])?
        };
        require(changed == 1, "Checkpoint intent changed during recovery")?;
        let message = if committed {
            format!(
                "Acknowledged checkpoint created before interruption: expected HEAD {}; current HEAD {head}. Successor must recheck before publication.",
                intent.expected_head
            )
        } else {
            format!(
                "Retired uncreated checkpoint intent: expected HEAD {}; current HEAD {head}. Prior work remains in the historical attempt and any named stash; fresh execution requires checks, review and validation.",
                intent.expected_head
            )
        };
        tx.execute("INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message) VALUES (?1,?2,?3,?4,'checkpoint.recovered','warning',?5)",params![self.project_id,intent.task,intent.attempt,now_ms(),message])?;
        tx.commit().map_err(Into::into)
    }
    pub fn delivery_pr_description(&self, run: &Run) -> Result<(String, String)> {
        let rows = self.db.connection().prepare("SELECT DISTINCT t.id,r.title,r.goal FROM attempt_delivery d JOIN attempts a ON a.id=d.attempt_id JOIN tasks t ON t.id=a.task_id JOIN task_revisions r ON r.task_id=a.task_id AND r.revision=a.revision WHERE a.project_id=?1 AND d.branch=(SELECT branch FROM attempt_delivery WHERE attempt_id=?2) AND (a.state='succeeded' OR a.id=?2) ORDER BY t.id")?.query_map(params![self.project_id,run.attempt],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let title = rows.first().map_or_else(
            || "Verified project changes".into(),
            |(_, title, _)| {
                if rows.len() == 1 {
                    title.clone()
                } else {
                    format!("{} (+{} tasks)", title, rows.len() - 1)
                }
            },
        );
        let mut body = String::from("Tasks included in this project branch:\n\n");
        for (id, title, goal) in rows {
            body.push_str(&format!("- #{id}: {title}\n  {goal}\n"));
        }
        body.push_str("\nVerification: required supervisor checks, independent code review, and independent validation passed for the published tree. Detailed records are retained in ktask RS.\n");
        Ok((title, body))
    }
    pub fn pending_delivery_handoff(&self, task: i64) -> Result<bool> {
        Ok(self.db.connection().query_row("SELECT EXISTS(SELECT 1 FROM attempt_delivery d JOIN attempts a ON a.id=d.attempt_id WHERE a.project_id=?1 AND d.handoff_target=?2 AND d.handoff_claimed_by IS NULL)",params![self.project_id,task],|r|r.get(0))?)
    }
    /// A delivery handed to this task by another task's attempt: an inserted prerequisite
    /// takes over the repaired task's uncommitted work. A task's own Stop hands the delivery
    /// back to itself and is not inherited work.
    pub fn inherits_delivery_handoff(&self, task: i64) -> Result<bool> {
        Ok(self.db.connection().query_row("SELECT EXISTS(SELECT 1 FROM attempt_delivery d JOIN attempts a ON a.id=d.attempt_id WHERE a.project_id=?1 AND d.handoff_target=?2 AND a.task_id<>?2 AND d.handoff_claimed_by IS NULL)",params![self.project_id,task],|r|r.get(0))?)
    }
    pub fn claim_delivery_handoff(
        &mut self,
        run: &Run,
        config: &DeliveryConfig,
        branch: Option<&str>,
        destination_url: &str,
    ) -> Result<bool> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let source: Option<i64> = tx.query_row("SELECT d.attempt_id FROM attempt_delivery d JOIN attempts a ON a.id=d.attempt_id WHERE a.project_id=?1 AND d.handoff_target=?2 AND d.handoff_claimed_by IS NULL ORDER BY d.attempt_id DESC LIMIT 1",params![self.project_id,run.task],|r|r.get(0)).optional()?;
        let Some(source) = source else {
            return Ok(false);
        };
        require(tx.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND execution_token=?2 AND state='running')",params![run.attempt,run.token],|r|r.get(0))?,"Delivery successor ownership lost")?;
        let current: (i64, String, String, String) = tx.query_row("SELECT row_version,mode,remote,base_branch FROM project_delivery WHERE project_id=?1",[self.project_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?.unwrap_or((0,"local".into(),"origin".into(),"main".into()));
        require(
            current
                == (
                    config.version,
                    config.mode.clone(),
                    config.remote.clone(),
                    config.base_branch.clone(),
                ),
            "Delivery configuration changed during handoff",
        )?;
        let prior: (String, String, String, String) = tx.query_row(
            "SELECT mode,remote,destination_url,base_branch FROM attempt_delivery WHERE attempt_id=?1",
            [source],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        if prior
            == (
                config.mode.clone(),
                config.remote.clone(),
                destination_url.into(),
                config.base_branch.clone(),
            )
        {
            // An unchanged target preserves the exact delivery state, including an
            // interrupted branch adoption that still needs to finish.
            tx.execute("INSERT INTO attempt_delivery(attempt_id,mode,remote,destination_url,base_branch,branch,stage,checkpoint_head,fetched_base,pushed_head,pr_url,pending_head,pending_tip,repair_origin_task,sync_cycles,retargeted) SELECT ?2,mode,remote,destination_url,base_branch,branch,stage,checkpoint_head,fetched_base,pushed_head,pr_url,pending_head,pending_tip,repair_origin_task,CASE WHEN restart_sync=1 THEN 0 ELSE sync_cycles END,retargeted FROM attempt_delivery WHERE attempt_id=?1",params![source,run.attempt])?;
        } else {
            // Keep the commit and task context, but discard the old destination's fetch,
            // push and PR state. A new proof is required before the new target is used.
            tx.execute("INSERT INTO attempt_delivery(attempt_id,mode,remote,destination_url,base_branch,branch,stage,checkpoint_head,repair_origin_task,sync_cycles,retargeted) SELECT ?2,?3,?4,?5,?6,?7,CASE WHEN checkpoint_head IS NOT NULL THEN ?8 ELSE ?9 END,checkpoint_head,repair_origin_task,0,CASE WHEN checkpoint_head IS NOT NULL THEN 1 ELSE 0 END FROM attempt_delivery WHERE attempt_id=?1",params![source,run.attempt,config.mode,config.remote,destination_url,config.base_branch,branch,Stage::Checkpointed,Stage::initial(&config.mode)])?;
        }
        tx.execute("UPDATE attempts SET base_commit=(SELECT base_commit FROM attempts WHERE id=?2) WHERE id=?1",params![run.attempt,source])?;
        // A Stop restarts from the checks at round 0 with no prior proof; an applied
        // replan keeps the repair round and evidence for its judge.
        tx.execute("INSERT INTO attempt_progress(attempt_id,repair_round,phase,context,evidence,verified_tree) SELECT ?2,CASE WHEN d.restart_sync=1 THEN 0 ELSE p.repair_round END,CASE WHEN d.restart_sync=1 THEN ?3 ELSE ?4 END,p.context || char(10) || 'Retained Git delivery after explicit restart or applied replan; regenerate proof before publication.',CASE WHEN d.restart_sync=1 THEN '' ELSE p.evidence END,'' FROM attempt_progress p JOIN attempt_delivery d ON d.attempt_id=p.attempt_id WHERE p.attempt_id=?1 ON CONFLICT(attempt_id) DO NOTHING",params![source,run.attempt,Phase::Check,Phase::Judge])?;
        tx.execute(
            "UPDATE attempt_delivery SET handoff_claimed_by=?2 WHERE attempt_id=?1",
            params![source, run.attempt],
        )?;
        tx.commit()?;
        Ok(true)
    }
    pub fn current_delivery_stage(&self, task: i64) -> Result<Option<Stage>> {
        self.db.connection().query_row("SELECT d.stage FROM attempt_delivery d JOIN attempts a ON a.id=d.attempt_id WHERE a.project_id=?1 AND a.task_id=?2 AND a.state IN ('running','paused','waiting')",params![self.project_id,task],|r|r.get(0)).optional().map_err(Into::into)
    }
    pub fn delivery_branch(&mut self, config: &DeliveryConfig) -> Result<String> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: Option<i64> = tx
            .query_row(
                "SELECT row_version FROM project_delivery WHERE project_id=?1",
                [self.project_id],
                |r| r.get(0),
            )
            .optional()?;
        require(
            version.unwrap_or(0) == config.version,
            "Delivery configuration changed during preflight",
        )?;
        let existing: Option<String> = tx.query_row("SELECT branch FROM project_delivery WHERE project_id=?1 AND mode='pr' AND remote=?2 AND base_branch=?3", params![self.project_id, config.remote, config.base_branch], |r| r.get(0)).optional()?.flatten();
        if let Some(branch) = existing {
            return Ok(branch);
        }
        let branch = format!(
            "ktask/project-{}-{}-{}",
            self.project_id,
            now_ms(),
            std::process::id()
        );
        tx.execute("INSERT INTO project_delivery(project_id,mode,remote,base_branch,branch) VALUES (?1,'pr',?2,?3,?4) ON CONFLICT(project_id) DO UPDATE SET branch=excluded.branch,owned_tip=NULL", params![self.project_id,config.remote,config.base_branch,branch])?;
        tx.commit()?;
        Ok(branch)
    }
    pub fn delivery_owned_tip(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT owned_tip FROM project_delivery WHERE project_id=?1",
                [self.project_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }
    pub fn record_delivery_tip(
        &mut self,
        run: &Run,
        expected: Option<&str>,
        head: &str,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require(tx.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND project_id=?2 AND execution_token=?3 AND state='running')", params![run.attempt,self.project_id,run.token], |r| r.get::<_,bool>(0))?,"Delivery attempt ownership lost")?;
        require(
            tx.execute(
                "UPDATE project_delivery SET owned_tip=?3 WHERE project_id=?1 AND owned_tip IS ?2",
                params![self.project_id, expected, head],
            )? == 1,
            "Published branch ownership changed",
        )?;
        require(
            tx.execute(
                "UPDATE attempt_delivery SET pushed_head=?2,stage=?3,pending_head=NULL,pending_tip=NULL WHERE attempt_id=?1",
                params![run.attempt, head, Stage::Pushed],
            )? == 1,
            "Delivery attempt disappeared",
        )?;
        tx.commit().map_err(Into::into)
    }
    pub fn ensure_attempt_delivery(
        &mut self,
        run: &Run,
        config: &DeliveryConfig,
        branch: Option<&str>,
        destination_url: &str,
    ) -> Result<DeliveryAttempt> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require(tx.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND project_id=?2 AND execution_token=?3 AND state='running')", params![run.attempt,self.project_id,run.token], |r| r.get::<_,bool>(0))?,"Delivery attempt ownership lost")?;
        tx.execute("INSERT OR IGNORE INTO attempt_delivery(attempt_id,mode,remote,destination_url,base_branch,branch,stage) VALUES (?1,?2,?3,?4,?5,?6,?7)", params![run.attempt,config.mode,config.remote,destination_url,config.base_branch,branch,Stage::initial(&config.mode)])?;
        tx.commit()?;
        self.attempt_delivery(run)
    }
    /// Reserve one distinct remote target before Git changes the checkout. Transport
    /// retries for that target and automatic ownership handoffs retain this count.
    pub fn begin_delivery_integration(&mut self, run: &Run, base: &str) -> Result<bool> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (cycles, previous): (i64, Option<String>) = tx.query_row("SELECT sync_cycles,fetched_base FROM attempt_delivery WHERE attempt_id=?1 AND EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND execution_token=?2 AND state='running')",params![run.attempt,run.token],|r|Ok((r.get(0)?,r.get(1)?)))?;
        let fresh = previous.as_deref() != Some(base) || cycles == 0;
        if fresh && cycles >= 6 {
            return Ok(false);
        }
        tx.execute("UPDATE attempt_delivery SET stage=?4,fetched_base=?2,sync_cycles=sync_cycles+?3 WHERE attempt_id=?1",params![run.attempt,base,i64::from(fresh),Stage::Integrating])?;
        tx.commit()?;
        Ok(true)
    }
    pub fn reset_delivery_verification(
        &mut self,
        run: &Run,
        head: &str,
        reason: &str,
    ) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous: Stage = tx.query_row(
            "SELECT stage FROM attempt_delivery WHERE attempt_id=?1",
            [run.attempt],
            |r| r.get(0),
        )?;
        let from = if previous == Stage::Integrating {
            super::workflow::Stage::Sync
        } else {
            super::workflow::Stage::Commit
        };
        super::workflow::record_recheck(&tx, run, from, reason)?;
        require(tx.execute("UPDATE attempt_delivery SET stage=?4,checkpoint_head=?3 WHERE attempt_id=?1 AND EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND execution_token=?2 AND state='running')",params![run.attempt,run.token,head,Stage::Checkpointed])? == 1,"Delivery ownership lost")?;
        require(tx.execute("UPDATE attempt_progress SET phase=?3,verified_tree='',evidence=context || char(10) || ?2,repeat_check_plan=NULL WHERE attempt_id=?1",params![run.attempt,reason,Phase::Check])? == 1,"Delivery proof missing")?;
        tx.commit().map_err(Into::into)
    }
    pub fn delivery_push_intent(&self, run: &Run, head: &str, expected: &str) -> Result<()> {
        require(self.db.connection().execute("UPDATE attempt_delivery SET pending_head=?3,pending_tip=?4 WHERE attempt_id=?1 AND EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND execution_token=?2 AND state='running')",params![run.attempt,run.token,head,expected])? == 1,"Delivery ownership lost")
    }
    pub fn pending_delivery_push(&self, run: &Run) -> Result<Option<(String, String)>> {
        Ok(self.db.connection().query_row("SELECT pending_head,pending_tip FROM attempt_delivery WHERE attempt_id=?1 AND pending_head IS NOT NULL",[run.attempt],|r|Ok((r.get(0)?,r.get(1)?))).optional()?)
    }
    pub fn finish_delivery_prepare(&mut self, run: &Run, base: &str) -> Result<()> {
        let tx = self
            .db
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require(tx.execute("UPDATE attempts SET base_commit=?3 WHERE id=?1 AND execution_token=?2 AND state='running' AND EXISTS(SELECT 1 FROM attempt_delivery WHERE attempt_id=?1 AND stage=?4)", params![run.attempt,run.token,base,Stage::Preparing])? == 1, "Delivery preparation ownership lost")?;
        tx.execute(
            "UPDATE attempt_delivery SET stage=?2,checkpoint_head=NULL WHERE attempt_id=?1",
            params![run.attempt, Stage::Work],
        )?;
        tx.commit().map_err(Into::into)
    }
    pub fn attempt_delivery(&self, run: &Run) -> Result<DeliveryAttempt> {
        self.db.connection().query_row("SELECT mode,remote,destination_url,base_branch,branch,stage,checkpoint_head,fetched_base,pushed_head,pr_url,retargeted FROM attempt_delivery WHERE attempt_id=?1", [run.attempt], |r| Ok(DeliveryAttempt { mode:r.get(0)?, remote:r.get(1)?, destination_url:r.get(2)?, base_branch:r.get(3)?, branch:r.get(4)?, stage:r.get(5)?, checkpoint_head:r.get(6)?, fetched_base:r.get(7)?, pushed_head:r.get(8)?, pr_url:r.get(9)?, retargeted:r.get(10)? })).map_err(Into::into)
    }
    /// Complete adoption only after Git is on the intended checkpoint and branch.
    /// An interrupted Git switch leaves this marker set for the next supervisor.
    pub fn complete_delivery_retarget(&self, run: &Run) -> Result<()> {
        require(self.db.connection().execute(
            "UPDATE attempt_delivery SET retargeted=0 WHERE attempt_id=?1 AND retargeted=1 AND stage=?4 AND EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND project_id=?2 AND execution_token=?3 AND state='running')",
            params![run.attempt, self.project_id, run.token, Stage::Checkpointed],
        )? == 1, "Delivery adoption ownership lost")
    }
    pub(crate) fn begin_checkpoint(&self, run: &Run, head: &str) -> Result<()> {
        let tx = Transaction::new_unchecked(self.db.connection(), TransactionBehavior::Immediate)?;
        // The workflow_delivery_transition trigger records a new intent. A retry can already be
        // Checkpointing, so record that start in the same transaction here.
        tx.execute(
            "INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
             SELECT a.project_id,a.task_id,a.id,?4,'workflow.delivery','info',d.stage
             FROM attempts a JOIN attempt_delivery d ON d.attempt_id=a.id
             WHERE a.id=?1 AND a.execution_token=?2 AND a.state='running' AND d.stage=?3",
            params![run.attempt, run.token, Stage::Checkpointing, now_ms()],
        )?;
        self.delivery_stage(run, Stage::Checkpointing, Some(head), None)?;
        tx.commit()?;
        Ok(())
    }

    pub fn delivery_stage(
        &self,
        run: &Run,
        stage: Stage,
        checkpoint: Option<&str>,
        base: Option<&str>,
    ) -> Result<()> {
        require(self.db.connection().execute("UPDATE attempt_delivery SET stage=?2,checkpoint_head=coalesce(?3,checkpoint_head),fetched_base=coalesce(?4,fetched_base) WHERE attempt_id=?1 AND EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND execution_token=?5 AND state='running')", params![run.attempt,stage,checkpoint,base,run.token])? == 1, "Delivery attempt ownership lost")?;
        self.delivery_report(run, stage)
    }
    fn delivery_report(&self, run: &Run, stage: Stage) -> Result<()> {
        self.db.connection().execute(
            "UPDATE attempts SET report=?3 WHERE id=?1 AND execution_token=?2 AND state='running'",
            params![run.attempt, run.token, format!("Git delivery · {stage}")],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{PrObservation, PrState, Stage, write_pr_observation};

    #[test]
    fn a_late_pr_observation_cannot_undo_newer_evidence_or_a_merge() -> super::Result<()> {
        let db = rusqlite::Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../migrations/0001_relational_state.sql"))?;
        // This tests the observation ordering independently of project registration.
        db.pragma_update(None, "foreign_keys", false)?;
        let url = "https://github.com/owner/Repo/pull/1";
        let write = |state, observed_at_ms| {
            write_pr_observation(
                &db,
                1,
                url,
                PrObservation {
                    state,
                    observed_at_ms,
                },
            )
        };
        let read = || {
            db.query_row(
            "SELECT state,observed_at_ms FROM pull_request_observations WHERE project_id=1 AND url=?1",
            [url.to_ascii_lowercase()], |r| Ok((r.get::<_, PrState>(0)?, r.get::<_, i64>(1)?)),
        )
        };
        write(PrState::Open, 2)?;
        write(PrState::Closed, 3)?;
        write(PrState::Open, 1)?;
        assert_eq!(read()?, (PrState::Closed, 3));
        write(PrState::Open, 4)?;
        assert_eq!(read()?, (PrState::Open, 4));
        write(PrState::Merged, 5)?;
        write(PrState::Closed, 6)?;
        assert_eq!(read()?, (PrState::Merged, 5));
        Ok(())
    }

    #[test]
    fn every_stage_name_round_trips_and_is_allowed_by_the_schema() {
        let allowed = include_str!("../../migrations/0001_relational_state.sql")
            .split_once("CREATE TABLE attempt_delivery (")
            .expect("attempt_delivery table")
            .1
            .lines()
            .find(|line| line.contains("stage TEXT NOT NULL CHECK"))
            .expect("stage constraint");
        for &stage in Stage::ALL {
            assert_eq!(Stage::parse(stage.as_str()), Some(stage));
            assert!(
                allowed.contains(&format!("'{stage}'")),
                "{stage} missing from schema"
            );
        }
        assert_eq!(allowed.matches('\'').count(), 2 * Stage::ALL.len());
        assert_eq!(Stage::parse("unknown"), None);
    }
}
