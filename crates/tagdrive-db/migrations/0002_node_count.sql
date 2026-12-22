-- Per-user node counter (quota.max_nodes, security review M3): maintained by triggers so every insert/delete path
-- (create, commit, purge) keeps it exact, and the cap check is O(1).
ALTER TABLE users ADD COLUMN node_count INTEGER NOT NULL DEFAULT 0 CHECK (node_count >= 0);
UPDATE users SET node_count = (SELECT COUNT(*) FROM nodes n WHERE n.owner_id = users.id);

CREATE TRIGGER nodes_count_insert AFTER INSERT ON nodes
BEGIN
    UPDATE users SET node_count = node_count + 1 WHERE id = NEW.owner_id;
END;

CREATE TRIGGER nodes_count_delete AFTER DELETE ON nodes
BEGIN
    UPDATE users SET node_count = node_count - 1 WHERE id = OLD.owner_id;
END;
