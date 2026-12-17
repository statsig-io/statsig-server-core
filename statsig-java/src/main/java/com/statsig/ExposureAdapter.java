package com.statsig;

/** Experimental delivery of standard events, including exposures and customer events. */
@FunctionalInterface
public interface ExposureAdapter {
  /**
   * Receives a JSON array of versioned Core delivery records on a background thread. Return true
   * only after accepting responsibility for the entire batch. False and exceptions allow bounded
   * retries. Use each record's deliveryId to recognize retries. SDK-generated diagnostics continue
   * to use the configured HTTP transport.
   *
   * <p>Set a timeout on destination I/O so each call returns. With bounded callback recovery, one
   * expired call can overlap a fresh batch. If both calls stay blocked, delivery cannot progress.
   *
   * @param recordsJson JSON snapshot containing captured identity and event time for each record
   * @return whether the entire batch was accepted
   */
  boolean send(String recordsJson);
}
