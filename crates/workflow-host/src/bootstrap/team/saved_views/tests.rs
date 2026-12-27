use super::*;
use workflow_store::MemoryLedger;

#[test]
fn changed_catalog_never_restores_an_old_view_or_a_previous_grant() {
    let db = MemoryLedger::default();
    let checkpoint=db.transact(|tx| {
        let mut state=Office::default();
        state.put(tx)?;
        let spec=json!({"schema":1,"kind":"inbox","columns":["summary"]});
        let page=filter::query(tx,1,"e",true,false,&spec)?.unwrap();
        let new=json!({"op":"save","name":"sample","spec":spec,"watermark":page["watermark"]});
        let created=apply(tx,1,"e",true,&new)?.unwrap();
        assert_eq!(created,json!({"id":1,"version":1}));
        assert!(Office::get(tx).is_err());
        state.put(tx)?;
        let first=tx.get("office",KEY)?.unwrap();
        let content:Value=serde_json::from_slice(&first).unwrap();
        assert_eq!(content["items"][0]["spec"]["columns"],json!(["id","summary"]));
        for label in ["cursor","watermark","rows","fields","next"] {
            assert!(!content.to_string().contains(label));
        }
        let page=filter::query(tx,1,"e",true,false,&spec)?.unwrap();
        let edit=json!({"op":"replace","id":1,"version":1,"name":"updated","spec":spec,"watermark":page["watermark"]});
        assert_eq!(apply(tx,1,"e",true,&edit)?.unwrap()["version"],2);
        state.put(tx)?;
        let tip=tx.get("office",TIP)?.unwrap();
        assert!(apply(tx,1,"e",true,&edit)?.is_err());
        assert_eq!(tx.get("office",TIP)?.unwrap(),tip);
        let newer=tx.get("office",KEY)?.unwrap();
        tx.put("office",KEY,first)?;
        assert!(load_catalog(tx).is_err());
        assert!(apply(tx,1,"e",true,&new).is_err());
        tx.put("office",KEY,newer.clone())?;
        assert_eq!(load_catalog(tx)?[0].name,"updated");
        Ok((tx.get("office","v1")?.unwrap(),tip,newer))
    }).unwrap();
    for (has_tip, has_catalog) in [(true, false), (false, true), (false, false)] {
        MemoryLedger::default()
            .transact(|tx| {
                tx.put("office", "resource_schema", b"1".to_vec())?;
                tx.put("office", "v1", checkpoint.0.clone())?;
                if has_tip {
                    tx.put("office", TIP, checkpoint.1.clone())?;
                }
                if has_catalog {
                    tx.put("office", KEY, checkpoint.2.clone())?;
                }
                assert!(Office::get(tx).is_err() || load_catalog(tx).is_err());
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn reject_ambiguous_wire_fields_and_unknown_cursors() {
    for bad in [
        br#"{"body":{"op":"share","id":1,"version":1,"recipient":2,"recipient":3}}"#.as_slice(),
        br#"{"body":{"op":"save","name":"a","watermark":"x","spec":{"schema":1,"schema":2}}}"#,
        br#"{"body":{"op":"save","name":"a","watermark":"x","spec":{},"actor":1}}"#,
    ] {
        assert!(check_call(bad).is_err());
    }
    assert!(validate_spec(&json!({"schema":1,"kind":"inbox","cursor":null})).is_err());
    assert!(validate_spec(&json!({"schema":1,"kind":"inbox","watermark":null})).is_err());
    let db = MemoryLedger::default();
    db.transact(|tx| {
        for bad in [
            br#"{"area":"view_query","body":{"op":"list","recipient":2}}"#.as_slice(),
            br#"{"area":"view_query","body":{"op":"export","format":"csv","format":"json","watermark":"x","spec":{}}}"#,
            br#"{"area":"view_query","body":{"op":"export","format":"csv","cursor":"x","watermark":"x","spec":{}}}"#,
        ]{
            assert!(query(tx,1,"e",true,bad)?.is_err());
        }
        Ok(())
    }).unwrap();
}
