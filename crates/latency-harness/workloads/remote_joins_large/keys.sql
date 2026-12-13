-- Negative IDs sort before Chinook. Each track reaches a different album.
INSERT INTO "Album" ("AlbumId", "Title", "ArtistId")
SELECT id, 'Album ' || id, 1 FROM generate_series(-10000, -1) AS id;

INSERT INTO "Track" ("TrackId", "Name", "AlbumId", "MediaTypeId", "Milliseconds", "UnitPrice")
SELECT id, 'Track ' || id, id, 1, 1000, 1.00 FROM generate_series(-10000, -1) AS id;

ANALYZE "Album";
ANALYZE "Track";
