// Copyright (C) 2023 Koen Bolhuis
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow};

use mpris::{PlaybackStatus, PlayerFinder};

use crate::config::Config;
use crate::filter::{FilterResult, filter_metadata};
use crate::player;
use crate::service::Service;
use crate::track::Track;

const POLL_INTERVAL: Duration = Duration::from_millis(500);

const MIN_LENGTH: Duration = Duration::from_secs(30);
const MIN_PLAY_TIME: Duration = Duration::from_secs(4 * 60);

fn get_min_play_time(config: &Config, track_length: Duration) -> Duration {
    config.min_play_time.unwrap_or_else(|| {
        if (track_length / 2) < MIN_PLAY_TIME {
            track_length / 2
        } else {
            MIN_PLAY_TIME
        }
    })
}

#[derive(Default)]
struct Playback {
    last_poll: Option<Instant>,
    elapsed: Duration,
    scrobbled: bool,
}

impl Playback {
    fn started(now: Instant) -> Self {
        Self {
            last_poll: Some(now),
            ..Self::default()
        }
    }

    fn pause(&mut self) {
        // The first poll after resume starts a new interval for the same listen.
        self.last_poll = None;
    }

    fn playing(&mut self, now: Instant) {
        if let Some(previous) = self.last_poll.replace(now) {
            self.elapsed += now.duration_since(previous);
        }
    }

    fn should_scrobble(&self, config: &Config, length: Option<Duration>) -> bool {
        !self.scrobbled
            && length.is_none_or(|length| length > MIN_LENGTH)
            && self.elapsed > get_min_play_time(config, length.unwrap_or(MIN_LENGTH))
    }
}

pub fn run(config: Config, services: Vec<Service>) -> Result<()> {
    let finder = PlayerFinder::new()
        .map_err(|err| anyhow!("{}", err))
        .context("Failed to connect to D-Bus")?;

    println!("Looking for an active MPRIS player...");

    let mut player = player::wait_for_player(&config, &finder);

    println!("Found active player {}", player.identity());

    let mut previous_track = Track::default();

    let mut playback = Playback::default();
    let mut track_start = SystemTime::now();

    loop {
        match player::playback_status(&player) {
            Some(PlaybackStatus::Playing) => {}
            Some(PlaybackStatus::Paused) => {
                playback.pause();
                // Another eligible player may start while this one is paused.
                if let Some(next) = player::find_active_player(&config, &finder) {
                    if next.unique_name() != player.unique_name()
                        || next.bus_name() != player.bus_name()
                    {
                        previous_track.clear();
                        playback = Playback::default();
                    }
                    player = next;
                } else {
                    thread::sleep(POLL_INTERVAL);
                }
                continue;
            }
            Some(PlaybackStatus::Stopped) | None => {
                println!(
                    "Player {} stopped, looking for a new MPRIS player...",
                    player.identity()
                );
                player = player::wait_for_player(&config, &finder);
                println!("Found active player {}", player.identity());
                previous_track.clear();
                playback = Playback::default();
                continue;
            }
        }

        let metadata = player
            .get_metadata()
            .map_err(|err| anyhow!("{}", err))
            .context("Failed to get metadata");

        let metadata = match metadata {
            Ok(metadata) => metadata,
            Err(err) => {
                eprintln!("{:?}", err);

                thread::sleep(POLL_INTERVAL);
                continue;
            }
        };

        let current_track = Track::from_metadata(&metadata);

        let length = metadata
            .length()
            .and_then(|length| if length.is_zero() { None } else { Some(length) });

        if current_track == previous_track {
            playback.playing(Instant::now());
            if playback.should_scrobble(&config, length) {
                let track_start = config
                    .use_track_start_timestamp
                    .unwrap_or(false)
                    .then_some(&track_start);

                match filter_metadata(&config, current_track, &metadata) {
                    Ok(FilterResult::Filtered(track)) | Ok(FilterResult::NotFiltered(track)) => {
                        for service in services.iter() {
                            match service.submit(&track, track_start) {
                                Ok(()) => {
                                    println!("Track submitted to {} successfully", service)
                                }
                                Err(err) => eprintln!("{:?}", err),
                            }
                        }
                    }
                    Ok(FilterResult::Ignored) => {}
                    Err(err) => eprintln!("{:?}", err),
                }

                playback.scrobbled = true;
            } else if playback.scrobbled && length.is_some_and(|length| playback.elapsed >= length)
            {
                playback = Playback::started(Instant::now());
                track_start = SystemTime::now();
            }
        } else {
            previous_track.clone_from(&current_track);

            playback = Playback::started(Instant::now());
            track_start = SystemTime::now();

            print!(
                "----\n\
                Now playing: {} - {}",
                current_track.artist(),
                current_track.title(),
            );
            if let Some(album) = current_track.album() {
                println!(" ({album})");
            }

            match filter_metadata(&config, current_track, &metadata) {
                Ok(FilterResult::Filtered(track)) | Ok(FilterResult::NotFiltered(track)) => {
                    for service in services.iter() {
                        match service.now_playing(&track) {
                            Ok(()) => println!("Status updated on {} successfully", service),
                            Err(err) => eprintln!("{:?}", err),
                        }
                    }
                }
                Ok(FilterResult::Ignored) => println!("Track ignored"),
                Err(err) => eprintln!("{:?}", err),
            }
        }

        thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_accumulates_only_playing_time() {
        let start = Instant::now();
        let mut playback = Playback::started(start);
        let length = Some(Duration::from_secs(120));
        let config = Config::default();

        playback.playing(start + Duration::from_secs(40));
        playback.pause();
        playback.pause();
        playback.playing(start + Duration::from_secs(140));
        assert_eq!(playback.elapsed, Duration::from_secs(40));
        assert!(!playback.should_scrobble(&config, length));

        playback.playing(start + Duration::from_secs(165));
        assert_eq!(playback.elapsed, Duration::from_secs(65));
        assert!(playback.should_scrobble(&config, length));
    }

    #[test]
    fn resuming_a_scrobbled_track_does_not_submit_it_again() {
        let start = Instant::now();
        let mut playback = Playback::started(start);
        let length = Some(Duration::from_secs(900));
        let config = Config::default();

        playback.playing(start + Duration::from_secs(250));
        assert!(playback.should_scrobble(&config, length));
        playback.scrobbled = true;
        playback.pause();
        playback.playing(start + Duration::from_secs(1250));
        playback.playing(start + Duration::from_secs(1500));
        assert_eq!(playback.elapsed, Duration::from_secs(500));
        assert!(!playback.should_scrobble(&config, length));
    }
}
