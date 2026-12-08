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

fn duration_percentage(d: Duration, percentage: f64) -> Duration {
    Duration::from_secs_f64(d.as_secs_f64() * percentage / 100.0)
}

fn get_min_play_time(config: &Config, track_length: Duration) -> Duration {
    let by_time = config
        .min_play_time
        .unwrap_or_else(|| Duration::min(track_length / 2, MIN_PLAY_TIME));

    let by_percentage = config
        .min_play_percentage
        .map_or(Duration::ZERO, |percentage| {
            duration_percentage(track_length, percentage)
        });

    Duration::max(by_time, by_percentage)
}

pub fn run(config: Config, services: Vec<Service>) -> Result<()> {
    let finder = PlayerFinder::new()
        .map_err(|err| anyhow!("{}", err))
        .context("Failed to connect to D-Bus")?;

    println!("Looking for an active MPRIS player...");

    let mut player = player::wait_for_player(&config, &finder);

    println!("Found active player {}", player.identity());

    let mut previous_track = Track::default();

    let mut timer = Instant::now();
    let mut current_play_time = Duration::from_secs(0);
    let mut scrobbled_current_song = false;
    let mut track_start = SystemTime::now();

    loop {
        if !player::is_active(&player) {
            println!(
                "----\n\
                Player {} stopped, looking for a new MPRIS player...",
                player.identity()
            );

            player = player::wait_for_player(&config, &finder);

            println!("Found active player {}", player.identity());

            previous_track.clear();

            timer = Instant::now();
            current_play_time = Duration::from_secs(0);
            scrobbled_current_song = false;
        }

        let status = player
            .get_playback_status()
            .map_err(|err| anyhow!("{}", err))
            .context("Failed to retrieve playback status");

        match status {
            Ok(PlaybackStatus::Playing) => {}
            Ok(_) => {
                thread::sleep(POLL_INTERVAL);
                continue;
            }
            Err(err) => {
                eprintln!("{:?}", err);

                thread::sleep(POLL_INTERVAL);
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
            if !scrobbled_current_song {
                let min_play_time = get_min_play_time(&config, length.unwrap_or(MIN_LENGTH));

                if length.map(|length| length > MIN_LENGTH).unwrap_or(true)
                    && current_play_time > min_play_time
                {
                    let track_start = config
                        .use_track_start_timestamp
                        .unwrap_or(false)
                        .then_some(&track_start);

                    match filter_metadata(&config, current_track, &metadata) {
                        Ok(FilterResult::Filtered(track))
                        | Ok(FilterResult::NotFiltered(track)) => {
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

                    scrobbled_current_song = true;
                }
            } else if length
                .map(|length| current_play_time >= length)
                .unwrap_or(false)
            {
                current_play_time = Duration::from_secs(0);
                scrobbled_current_song = false;
                track_start = SystemTime::now();
            }

            current_play_time += timer.elapsed();
            timer = Instant::now();
        } else {
            previous_track.clone_from(&current_track);

            timer = Instant::now();
            current_play_time = Duration::from_secs(0);
            scrobbled_current_song = false;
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
    fn test_duration_percentage() {
        assert_eq!(
            duration_percentage(Duration::from_secs(1234), 49.1),
            Duration::from_secs_f64(605.894)
        );
    }

    #[test]
    fn test_get_min_play_time() {
        let track_length = Duration::from_secs(215); // 3m35s

        assert_eq!(
            get_min_play_time(&Config::default(), track_length),
            track_length / 2
        );

        assert_eq!(
            get_min_play_time(
                &Config {
                    min_play_time: Some(Duration::from_secs(30)),
                    ..Default::default()
                },
                track_length
            ),
            Duration::from_secs(30)
        );

        assert_eq!(
            get_min_play_time(
                &Config {
                    min_play_percentage: Some(75.0),
                    ..Default::default()
                },
                track_length
            ),
            Duration::from_secs_f32(161.25)
        );

        assert_eq!(
            get_min_play_time(
                &Config {
                    min_play_time: Some(Duration::from_secs(30)),
                    min_play_percentage: Some(50.0),
                    ..Default::default()
                },
                track_length
            ),
            Duration::from_secs_f64(107.5)
        );
    }
}
