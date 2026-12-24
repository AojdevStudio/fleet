//! The Fleet broker's board: the setting, one read, and the poll loop that a save wakes.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{Engine, EngineError, deadline};
use crate::broker::{self, BrokerSetting};
use crate::model::Timed;
use crate::sync::RwLockExt;

/// Result of a one-off live connection check to a Fleet broker address and token file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetBrokerTestSummary")]
#[serde(rename_all = "camelCase")]
pub struct BrokerTestSummary {
    pub address: String,
    pub environments: u32,
    pub held: u32,
    pub waiting: u32,
}

impl Engine {
    /// Reads the approved projects on every machine, for the Projects page. Blocks until the slowest
    /// machine answers or its limit ends. Demo data reads nothing. The answer carries the number of
    /// the settings it was read under.
    ///
    /// # Errors
    ///
    /// A sentence when the approval file beside the inventory can't be used, or a setting was saved
    /// during the read.
    pub fn read_projects(&self) -> Result<crate::projects::ProjectsRead, String> {
        self.read_projects_with(&crate::projects::Fleet::installed())
    }

    pub(crate) fn read_projects_with(
        &self,
        fleet: &crate::projects::Fleet,
    ) -> Result<crate::projects::ProjectsRead, String> {
        let (config, settings_revision) = self.config_and_revision();
        let view = if config.demo_mode {
            Ok(crate::demo_projects::view(chrono::Utc::now()))
        } else {
            let path = self.inventory_path().with_file_name("projects.toml");
            crate::projects::read_view(&path, fleet, || self.current_board())
        };
        // A number that moved on also shows a setting that was changed and changed back.
        if self.config_and_revision().1 != settings_revision {
            return Err("The settings changed during the check. Check again.".into());
        }
        Ok(crate::projects::ProjectsRead {
            settings_revision,
            view: view?,
        })
    }

    /// The last saved health and drift answer, for the Overview. Reads one file beside the inventory
    /// and asks no machine. Demo data reads nothing.
    ///
    /// # Errors
    ///
    /// A sentence when the file is there and can't be used, or a setting was saved during the read.
    pub fn read_checks(&self) -> Result<crate::read_checks::ChecksRead, String> {
        use crate::read_checks::{ChecksRead, FILE_NAME, read_view};
        let (config, settings_revision) = self.config_and_revision();
        let view = if config.demo_mode {
            crate::demo_checks::view(chrono::Utc::now())
        } else {
            read_view(&self.inventory_path().with_file_name(FILE_NAME))?
        };
        if self.config_and_revision().1 != settings_revision {
            return Err("The settings changed during the read. Refresh again.".into());
        }
        Ok(ChecksRead {
            settings_revision,
            view,
        })
    }

    /// The board, only when the latest read of it worked.
    fn current_board(&self) -> Result<crate::broker::view::FleetBoard, String> {
        use crate::broker::view::BrokerView;
        match self.view().broker {
            BrokerView::Current { read, .. } => Ok(read.board),
            BrokerView::Failed { error, .. } => Err(error),
            BrokerView::Checking { .. } => Err("its first read has not finished.".into()),
            BrokerView::NotConfigured => Err("no address is set. Add it under Load balancing.".into()),
        }
    }

    /// The saved broker setting.
    pub fn broker_setting(&self) -> Option<BrokerSetting> {
        self.config().broker
    }

    /// Tests a Fleet broker address and token file without changing the saved setting.
    ///
    /// # Errors
    ///
    /// [`EngineError::Invalid`] if the inputs fail validation or the live read fails.
    pub async fn test_broker(&self, address: &str, token_file: &str) -> Result<BrokerTestSummary, EngineError> {
        let Some(setting) = BrokerSetting::parse(address, token_file).map_err(EngineError::Invalid)? else {
            return Err(EngineError::Invalid(
                "Enter both the Fleet service address and its token file.".into(),
            ));
        };
        let reading = Arc::new(AtomicBool::new(false));
        let read = async {
            broker::read_board(&self.broker_http, &self.broker_tokens, &setting, &reading, || true)
                .await
                .map_err(|e| e.to_string())
        };
        let board = deadline::within("The Fleet service check", deadline::BROKER, read)
            .await
            .map_err(EngineError::Invalid)?
            .ok_or_else(|| EngineError::Invalid("The Fleet service check was cancelled.".into()))?;
        let env_count = board.policy.hosts.values().map(|h| h.environments.len()).sum::<usize>();
        Ok(BrokerTestSummary {
            address: setting.address.to_string(),
            environments: u32::try_from(env_count).unwrap_or(u32::MAX),
            held: board.totals.held,
            waiting: board.totals.waiting,
        })
    }

    /// Saves the broker setting. Both blank removes it. The board read under the old setting is
    /// dropped in the same step, and the poll loop is woken to read the new one.
    ///
    /// # Errors
    ///
    /// [`EngineError::Invalid`] with the sentence from [`BrokerSetting::parse`], or
    /// [`EngineError::Storage`] when the settings file can't be written.
    pub fn set_broker(&self, address: &str, token_file: &str) -> Result<(), EngineError> {
        let setting = BrokerSetting::parse(address, token_file).map_err(EngineError::Invalid)?;
        // The observation lock spans the save, so the setting and its board change in one step.
        let mut obs = self.obs.write_locked();
        self.update_config(|c| c.broker = setting.clone())?;
        obs.broker.save(setting);
        drop(obs);
        self.broker_wake.notify_one();
        self.view_changed();
        Ok(())
    }

    /// Live data reads the broker when a setting is saved. Demo data shows a fictional board, and the
    /// poll loop starts no read while it is on.
    pub fn reads_broker(&self) -> bool {
        !self.config().demo_mode && self.obs.read_locked().broker.next_read().is_some()
    }

    /// Reads the board once under the current setting. The result lands only if the setting was
    /// not saved again while the read ran.
    pub async fn poll_broker(&self) {
        let Some((revision, setting, reading)) = self.obs.read_locked().broker.next_read() else {
            return;
        };
        let read = async {
            // Checked once, after the token read and before the request is sent.
            let current = || !self.config().demo_mode && self.obs.read_locked().broker.is_current(revision);
            Ok::<_, String>(
                broker::read_board(&self.broker_http, &self.broker_tokens, &setting, &reading, current).await,
            )
        };
        // The screen gets the whole sentence. The log gets a reason with no token file path.
        let result = match deadline::within("The Fleet service read", deadline::BROKER, read).await {
            // The setting was saved, or demo data turned on, during the token read. Nothing was sent.
            Ok(Ok(None)) => return,
            Ok(Ok(Some(board))) => Ok(board),
            Ok(Err(e)) => Err((e.to_string(), e.for_log())),
            Err(missed) => Err((missed.clone(), missed)),
        };
        let logged = result.as_ref().err().map(|(_, log)| log.clone());
        let now = Utc::now();
        let landed = self.obs.write_locked().broker.land(
            revision,
            result
                .map(|b| Timed::new(now, b))
                .map_err(|(shown, _)| Timed::new(now, shown)),
        );
        // A failure under a replaced setting is dropped unseen, so it is not logged either. The
        // address holds no username, password, path or query, by `BrokerAddress::parse`.
        if landed && let Some(reason) = logged {
            tracing::warn!("Fleet broker read of {} failed: {reason}", setting.address);
        }
    }

    /// Runs `hook` on the blocking thread before each token file read, so a test can hold one.
    /// The app is built without `test-support`, so it can't call this.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_token_hook(mut self, hook: std::sync::Arc<dyn Fn() + Send + Sync>) -> Self {
        self.broker_tokens.before_read = Some(hook);
        self
    }

    /// Asks [`Engine::poll_broker_loop`] for a read, as Refresh Now does.
    pub fn refresh_broker(&self) {
        self.broker_wake.notify_one();
    }

    /// Reads the board, then waits `period` after the read finishes, or until a save or
    /// [`Engine::refresh_broker`] wakes it. `after_read` runs after each read, before the wait. A
    /// wake is kept until this loop waits, so a save or refresh while a read runs, or between a
    /// read and the wait, starts the next read when that read ends.
    pub async fn poll_broker_loop(&self, period: Duration, mut after_read: impl FnMut()) {
        loop {
            if self.reads_broker() {
                self.poll_broker().await;
                after_read();
            }
            tokio::select! {
                () = tokio::time::sleep(period) => {}
                () = self.broker_wake.notified() => {}
            }
        }
    }
}
