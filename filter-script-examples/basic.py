#!/usr/bin/env python

import sys

# Filter scripts receive the track artist, title, album, comma-separated list of genres,
# comma-separated list of album artists and url on separate lines of their standard input...

artist, title, album, genres, album_artists, url = (l.rstrip() for l in sys.stdin.readlines())
genres = genres.split(',')
album_artists = album_artists.split(',')

# ...and should provide artist, title and album on the corresponding lines of the
# standard output

print(artist, title, album, sep='\n')
