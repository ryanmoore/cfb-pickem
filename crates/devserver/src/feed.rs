//! A results feed read from a saved response, for running the refresh locally without a key or a network.

use std::fs;
use std::path::PathBuf;

use pickem_core::cfbd::parse_games;
use pickem_core::results_feed::{FeedGame, ResultsFeed};

pub struct FileFeed(pub PathBuf);

impl ResultsFeed for FileFeed {
    async fn games(&self, _year: u16) -> Result<Vec<FeedGame>, String> {
        parse_games(&fs::read_to_string(&self.0).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    }
}
