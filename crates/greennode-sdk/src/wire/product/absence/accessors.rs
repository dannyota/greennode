use super::*;

impl Error {
    pub(crate) fn classified_source(
        &self,
    ) -> Result<Option<&ClassifiedSource>, crate::error::terminal::Refused> {
        self.check_receipt_refusal()?;
        for error in self.chain() {
            match absence_layer(error)? {
                Some(AbsenceLayer::Receipt(absence)) => return Ok(absence.proof.as_ref()),
                Some(AbsenceLayer::Witness(_)) => return Ok(None),
                None => {}
            }
            if let Some(proof) = error.own_receipt_detail::<ClassifiedStatusProof>()? {
                return Ok(Some(&proof.0));
            }
        }
        Ok(None)
    }

    pub(crate) fn absence_sources(
        &self,
        target: AbsenceRoute,
        ids: &[&str],
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
        let Some(source) = self.absence_receipt(target, ids)? else {
            return Ok(None);
        };
        Ok(Some(source.proof.sources()?.clone()))
    }

    pub(crate) fn message_id_absence_sources(
        &self,
        target: AbsenceRoute,
        ids: &[&str],
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
        let Some(source) = self.absence_receipt(target, ids)? else {
            return Ok(None);
        };
        if !source.message_id_absence {
            return Ok(None);
        }
        Ok(Some(source.proof.sources()?.clone()))
    }

    pub(crate) fn empty_absence_sources(
        &self,
        target: AbsenceRoute,
        ids: &[&str],
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
        let Some(source) = self.absence_receipt(target, ids)? else {
            return Ok(None);
        };
        if !source.empty_absence {
            return Ok(None);
        }
        Ok(Some(source.proof.sources()?.clone()))
    }

    pub(crate) fn database_absence_sources(
        &self,
        target: AbsenceRoute,
        ids: &[&str],
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
        let Some(source) = self.absence_receipt(target, ids)? else {
            return Ok(None);
        };
        if !source.database_absence {
            return Ok(None);
        }
        Ok(Some(source.proof.sources()?.clone()))
    }

    pub(crate) fn glb_absence_sources(
        &self,
        target: AbsenceRoute,
        ids: &[&str],
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
        let Some(source) = self.absence_receipt(target, ids)? else {
            return Ok(None);
        };
        if !source.glb_absence {
            return Ok(None);
        }
        Ok(Some(source.proof.sources()?.clone()))
    }

    pub(crate) fn bad_request_absence_sources(
        &self,
        target: AbsenceRoute,
        id: &str,
    ) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
        let proof = self.receipt_detail::<BadRequestAbsence>()?;
        let Some(proof) = proof.filter(|_| target.resource_ids() == Some(1)) else {
            return Ok(None);
        };
        let sources = proof.0.sources()?;
        let mut receipts = sources.receipts();
        let (Some(receipt), None) = (receipts.next(), receipts.next()) else {
            return Ok(None);
        };
        Ok(receipt
            .request()
            .is_some_and(|request| request.decides(target, &[id]))
            .then(|| sources.clone()))
    }

    fn absence_receipt(
        &self,
        target: AbsenceRoute,
        ids: &[&str],
    ) -> Result<Option<&ClassifiedSource>, crate::error::terminal::Refused> {
        if self.receipt_refused() {
            return Err(crate::error::terminal::Refused);
        }
        if target.resource_ids() != Some(ids.len()) {
            return Ok(None);
        }
        for error in self.chain() {
            if let Some(absence) = error.own_receipt_detail::<CleanAbsence>()?
                && absence
                    .witness
                    .matches(target.operation, target.method, target.route)
                && let Some(proof) = absence
                    .proof
                    .as_ref()
                    .filter(|proof| proof.decides(target, ids))
            {
                return Ok(Some(proof));
            }
        }
        Ok(None)
    }
}
