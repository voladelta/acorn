//! Import pages are staged on the chat's connection, then published into
//! the indexed log together. `more` belongs to each original message.

use super::*;

impl Memory {
  /// Stage incoming import pages outside the log. SQLite discards TEMP
  /// at disconnect, so a crash before publication leaves no partial chat.
  pub(crate) fn begin_import(&self) -> Result<()> {
    self.db.execute_batch(
      "drop table if exists temp.import_pages;
      create temp table import_pages (kind text, text text, date text, more integer, size integer)",
    )?;
    Ok(())
  }

  /// Let go of the pages still staged: those of an import that failed.
  pub(crate) fn end_import(&self) {
    if let Err(err) = self.db.execute_batch("drop table if exists temp.import_pages") {
      eprintln!("memory: staged import: {err}");
    }
  }

  /// Keep just the page sizes for the batch estimate as the text goes to disk.
  pub(crate) fn stage_import(&mut self, msgs: Vec<crate::import::Msg>) -> Result<Vec<usize>> {
    let mut sizes = Vec::with_capacity(msgs.len());
    let tx = self.db.transaction()?;
    {
      let mut insert = tx.prepare_cached("insert into temp.import_pages values (?, ?, ?, ?, ?)")?;
      for m in msgs {
        let page = root(
          0,
          Msg {
            date: Some(m.date),
            more: m.more,
            imported: true,
            ..Msg::new(m.kind, m.text)
          },
        );
        insert.execute(params![page.kind.as_str(), page.text, page.date, page.more, page.size])?;
        sizes.push(page.size);
      }
    }
    tx.commit()?;
    Ok(sizes)
  }

  pub(crate) fn finish_import(&mut self, said: u64) -> Result<()> {
    anyhow::ensure!(self.open == 0, "a chat message is still open");
    let tx = self.db.transaction()?;
    let n = tx.execute(
      "insert into msgs (log,i,kind,text,date,images,imported,line,more,size)
        select '', ?1 + rowid - 1, kind, text, date, '[]', 1, null, more, size from temp.import_pages",
      [self.count],
    )?;
    tx.execute(
      "insert into import_batch values (1,?,?,?,0,0)",
      params![self.count, self.count + n as u64, said],
    )?;
    tx.execute_batch("drop table temp.import_pages")?;
    tx.commit()?;
    self
      .sides
      .extend((self.count..self.count + n as u64).map(|i| (i, super::Side::Import)));
    self.publish(n as u64);
    // Imported chats are historical archives, not live hot turns.
    self.hot_from = self.count;
    self.save()?;
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn page(text: &str, more: bool) -> crate::import::Msg {
    crate::import::Msg {
      kind: Kind::User,
      text: text.into(),
      date: iso_now(),
      more,
    }
  }

  #[test]
  fn only_a_published_import_is_visible_and_purge_follows_message_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    mem.begin_import().unwrap();
    mem.stage_import(vec![page("abandoned", false)]).unwrap();
    drop(mem);

    let mut mem = Memory::load(dir.path()).unwrap();
    assert_eq!(mem.count, 0);
    mem.begin_import().unwrap();
    mem
      .stage_import(vec![page("first", false), page("middle", true)])
      .unwrap();
    mem
      .stage_import(vec![page("continued", false), page("last", false)])
      .unwrap();
    assert!(mem.holding("middle").is_none());
    mem.db.execute_batch("create temp trigger interrupt before insert on msgs when new.i = 2 begin select raise(abort, 'interrupted'); end").unwrap();
    assert!(mem.finish_import(3).is_err());
    assert_eq!(mem.count, 0);
    assert!(mem.holding("first").is_none());
    mem.db.execute_batch("drop trigger interrupt").unwrap();
    mem.finish_import(3).unwrap();
    drop(mem);

    let mut mem = Memory::load(dir.path()).unwrap();
    assert_eq!(mem.count, 4);
    assert_eq!(mem.hot_from, 4);
    assert_eq!(
      mem
        .db
        .query_row("select a,b,said from import_batch", [], |r| Ok((
          r.get::<_, u64>(0)?,
          r.get::<_, u64>(1)?,
          r.get::<_, u64>(2)?
        )))
        .unwrap(),
      (0, 4, 3)
    );
    assert!(mem.search(CHAT, "continued", 1).starts_with("2|"));
    mem.purge(None, 2).unwrap();
    let texts = |mem: &Memory| (0..mem.count).map(|i| mem.message(i).unwrap().text).collect::<Vec<_>>();
    assert_eq!(texts(&mem), ["first", PURGED, PURGED, "last"]);
    mem.unpurge(None, 1).unwrap();
    assert_eq!(texts(&mem), ["first", "middle", "continued", "last"]);
  }

  #[test]
  fn unbuilt_import_renders_as_explicit_unavailable_marker_across_reload() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    mem
      .push(vec![Msg::new(Kind::User, "chat 0"), Msg::new(Kind::Acorn, "chat 1")])
      .unwrap();
    mem
      .store(&[
        (Part::new(0, 0), "summary 0".into()),
        (Part::new(0, 1), "summary 1".into()),
      ])
      .unwrap();
    mem.fit(false);
    mem.begin_import().unwrap();
    mem
      .stage_import(vec![
        crate::import::Msg {
          kind: Kind::User,
          text: "imported 2".into(),
          date: "2023-05-10T09:00:00Z".into(),
          more: false,
        },
        crate::import::Msg {
          kind: Kind::Acorn,
          text: "imported 3".into(),
          date: "2023-05-10T09:01:00Z".into(),
          more: false,
        },
      ])
      .unwrap();
    mem.finish_import(2).unwrap();
    mem
      .push(vec![Msg::new(Kind::User, "chat 4"), Msg::new(Kind::Acorn, "chat 5")])
      .unwrap();
    mem
      .store(&[
        (Part::new(0, 4), "summary 4".into()),
        (Part::new(0, 5), "summary 5".into()),
      ])
      .unwrap();
    mem.fit(false);
    drop(mem);

    let mem = Memory::load(dir.path()).unwrap();
    let blocks: String = mem.view_blocks(6).into_iter().map(|b| b.text).collect();
    assert!(blocks.contains("0+1|summary 0"), "{blocks}");
    assert!(blocks.contains("1+1|summary 1"), "{blocks}");
    assert!(
      blocks.contains("2+2|(messages 2..=3 not summarized yet: unfold or search)"),
      "{blocks}"
    );
    assert!(blocks.contains("4+1|summary 4"), "{blocks}");
    assert!(blocks.contains("5+1|summary 5"), "{blocks}");
    // Imported messages carry explicit provenance in `show()`.
    assert_eq!(mem.message(2).unwrap().show(), "user [imported 2023-05-10]: imported 2");
    assert_eq!(mem.message(3).unwrap().show(), "ai [imported 2023-05-10]: imported 3");
  }
}
