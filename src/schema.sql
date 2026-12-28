CREATE TABLE messages (
    id TEXT PRIMARY KEY NOT NULL,
    at INTEGER NOT NULL,
    body TEXT NOT NULL
);
CREATE TABLE tickets (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id TEXT NOT NULL,
    message_id TEXT NOT NULL UNIQUE,
    created INTEGER NOT NULL,
    filter_score REAL CHECK(filter_score BETWEEN 0 AND 1),
    state TEXT NOT NULL DEFAULT 'waiting' CHECK(state IN ('waiting','running','done')),
    attempts INTEGER NOT NULL DEFAULT 0,
    held_reply TEXT
);
CREATE INDEX queue ON tickets(state, id);
-- Keep each message body in exactly one place, even when it is also context.
CREATE TABLE ticket_messages (
    ticket_id INTEGER NOT NULL REFERENCES tickets ON DELETE CASCADE,
    message_id TEXT NOT NULL REFERENCES messages ON DELETE CASCADE,
    recent INTEGER NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY(ticket_id, recent, position)
);
CREATE INDEX references_by_message ON ticket_messages(message_id);
CREATE TABLE decisions (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id TEXT UNIQUE NOT NULL,
    ticket_id INTEGER UNIQUE REFERENCES tickets ON DELETE SET NULL,
    channel_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    stage TEXT NOT NULL,
    outcome TEXT NOT NULL,
    reason TEXT NOT NULL,
    filter_score REAL CHECK(filter_score BETWEEN 0 AND 1),
    verdict TEXT
);
CREATE INDEX latest_decisions ON decisions(at);
CREATE TABLE posts (
    ticket_id INTEGER PRIMARY KEY REFERENCES tickets ON DELETE CASCADE,
    nonce TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK(state IN ('sending','sent')),
    sent_id TEXT,
    at INTEGER NOT NULL
);
-- A null user denotes a global agent run. Other rows count admitted tickets.
CREATE TABLE usage (user_id TEXT, at INTEGER NOT NULL);
CREATE INDEX usage_window ON usage(user_id, at);
-- Remember deleted IDs and earlier messages in rejected bursts so that
-- replayed gateway events cannot reopen them.
CREATE TABLE ignored_messages (id TEXT PRIMARY KEY NOT NULL, at INTEGER NOT NULL);
CREATE TABLE filter_calls (user_id TEXT NOT NULL, at INTEGER NOT NULL);
CREATE INDEX filter_by_user ON filter_calls(user_id, at);
CREATE INDEX filter_by_time ON filter_calls(at);
-- Filtered questions have no ticket. Keep references only when reviewing.
CREATE TABLE screened_messages (
    question TEXT NOT NULL REFERENCES decisions(message_id) ON DELETE CASCADE,
    message_id TEXT NOT NULL REFERENCES messages ON DELETE CASCADE,
    recent INTEGER NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY(question, recent, position)
);
CREATE TABLE improvements (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    trigger TEXT NOT NULL,
    state TEXT NOT NULL,
    cursor INTEGER NOT NULL,
    notes TEXT NOT NULL,
    exported INTEGER NOT NULL DEFAULT 0,
    report TEXT
);
PRAGMA user_version = 1;
