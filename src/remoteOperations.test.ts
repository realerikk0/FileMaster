import { describe, expect, it } from "vitest";
import { newerOperation, operationLabel, type RemoteOperation } from "./remoteOperations";
const result = (overrides: Partial<RemoteOperation> = {}): RemoteOperation => ({operationId:"o",requestId:"r",sessionId:"s",sessionGeneration:"g",status:"succeeded",completedStage:"os_applied",verification:"unverified",stateRevision:3,observedAt:1,result:null,error:null,retryPolicy:"query_first",...overrides});
describe("remote operation evidence",()=>{
  it("does not claim application success from injection",()=>{expect(operationLabel(result())).toContain("应用效果未确认");expect(operationLabel(result({status:"unknown"}))).toContain("不要重复");});
  it("rejects stale session generations and late replies",()=>{const current=result();expect(newerOperation(current,result({stateRevision:2}),"s","g")).toBe(current);expect(newerOperation(current,result({sessionGeneration:"old",stateRevision:9}),"s","g")).toBe(current);expect(newerOperation(current,result({stateRevision:4}),"s","g")?.stateRevision).toBe(4);});
});
