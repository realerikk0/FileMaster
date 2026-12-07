import { useEffect, useRef, useState } from "react";
import { command, desktop, errorMessage } from "./bridge";
import { remoteSessions } from "./remote";
import { useRemoteStatus } from "./useRemoteStatus";

type ClientGrant = {clientId:string;label:string;sessionIds:string[];toolNames:string[];localRoots:string[];remoteRoots:string[];transferIds:string[];expiresAtMs:number};
type McpState = {ready:boolean;error?:string;endpoint?:string;clients:ClientGrant[]};
const readTools=["sessions_list","session_state","screen_capture","clipboard_read","operation_get","events_poll","windows_list","ui_tree"];
const inputTools=["control_acquire","control_release","input_key","input_pointer","clipboard_write","input_paste","window_focus","ui_action"];
const fileTools=["file_transfer_start","file_transfer_status","file_transfer_resume","file_transfer_cancel"];

export function McpSettings() {
  const {status}=useRemoteStatus();
  const sessions=remoteSessions(status).filter(s=>s.role==="controller"&&s.state==="active"&&(s.operation_version??0)>=1);
  const hosts=remoteSessions(status).filter(s=>s.role==="host");
  const [state,setState]=useState<McpState>({ready:false,clients:[]});
  const [sessionId,setSessionId]=useState("");
  const [label,setLabel]=useState("本机 AI 客户端");
  const [input,setInput]=useState(false);
  const [files,setFiles]=useState(false);
  const [sourceRoots,setSourceRoots]=useState("");
  const [remoteRoots,setRemoteRoots]=useState("");
  const [transferIds,setTransferIds]=useState("");
  const [config,setConfig]=useState("");
  const [error,setError]=useState("");
  const [busy,setBusy]=useState(false);
  const [recoveryChecked,setRecoveryChecked]=useState(false);
  const [hostId,setHostId]=useState("");
  const [targetPath,setTargetPath]=useState("");
  const [replace,setReplace]=useState(false);
  const [targetGrants,setTargetGrants]=useState<Record<string,boolean>>({});
  const hostScope=useRef(hostId);hostScope.current=hostId;
  const [targetBusy,setTargetBusy]=useState(false);
  const refreshTargets=async(peerId:string)=>{const value=await command<Record<string,boolean>>("remote_target_grants",{peerId});if(hostScope.current===peerId)setTargetGrants(value);};
  const editTarget=async(action:"authorize_remote_target"|"revoke_remote_target",path:string)=>{
    const peerId=hostId;setTargetBusy(true);setError("");
    try{await command(action,{peerId,path,...(action==="authorize_remote_target"?{allowReplace:replace}:{})});await refreshTargets(peerId);}catch(e){if(hostScope.current===peerId)setError(errorMessage(e));}finally{setTargetBusy(false);}
  };
  const refresh=()=>command<McpState>("mcp_status").then(setState);
  useEffect(()=>{if(!desktop)return;void refresh().catch(e=>setError(errorMessage(e)));const timer=window.setInterval(()=>void refresh().catch(()=>undefined),3000);return()=>clearInterval(timer);},[]);
  useEffect(()=>{setTargetGrants({});if(!hostId)return;let disposed=false;const peerId=hostId;void command<Record<string,boolean>>("remote_target_grants",{peerId}).then(value=>{if(!disposed&&hostScope.current===peerId)setTargetGrants(value);}).catch(e=>{if(!disposed)setError(errorMessage(e));});return()=>{disposed=true;};},[hostId]);
  const grant=async()=>{
    setBusy(true);setError("");setConfig("");
    try {
      const tools=[...readTools,...(input?inputTools:[]),...(files?fileTools:[])].map(t=>`filemaster_${t}`);
      const lines=(s:string)=>s.split(/\r?\n/).map(v=>v.trim()).filter(Boolean);
      const result=await command<{configPath:string}>("mcp_grant",{grant:{clientId:"",label,sessionIds:[sessionId],toolNames:tools,localRoots:files?lines(sourceRoots):[],remoteRoots:files?lines(remoteRoots):[],transferIds:files?lines(transferIds):[],expiresAtMs:Date.now()+3600_000}});
      setConfig(result.configPath);await refresh();
    }catch(e){setError(errorMessage(e));}finally{setBusy(false);}
  };
  return <section className="settings-section mcp-settings" aria-label="MCP客户端与接收目录授权">
    <h2>本机 AI / MCP 客户端</h2>
    <p>只授权下方选定的现有远控会话，1 小时后到期。重连、重启后需重新授权。</p>
    <p role="status">{state.ready?"本机接入已就绪":state.error||"本机接入未就绪"}</p>
    <fieldset disabled={!desktop||busy||!state.ready}>
      <label className="form-field"><span>客户端名称</span><input value={label} onChange={e=>setLabel(e.target.value)} maxLength={128}/></label>
      <label className="form-field"><span>授权远端会话</span><select aria-label="授权远端会话" value={sessionId} onChange={e=>setSessionId(e.target.value)}><option value="">请选择已连接的远端</option>{sessions.map(s=><option key={s.id} value={s.id}>{s.peer_name} · {s.id.slice(0,8)}</option>)}</select></label>
      <p>基本权限：读取会话、远端截图、文字剪贴板、窗口及控件树、操作记录。</p>
      <label className="toggle-row"><span>允许键鼠输入、修改剪贴板、聚焦窗口及修改控件</span><input type="checkbox" checked={input} onChange={e=>setInput(e.target.checked)}/></label>
      <label className="toggle-row"><span>允许文件传输、查询、取消与续传</span><input type="checkbox" checked={files} onChange={e=>setFiles(e.target.checked)}/></label>
      {files&&<>
        <label className="form-field"><span>本机可发送目录，每行一个绝对路径</span><textarea value={sourceRoots} onChange={e=>setSourceRoots(e.target.value)} placeholder="/Users/…/测试修复包"/></label>
        <label className="form-field"><span>额外远端目标目录，每行一个绝对路径</span><textarea value={remoteRoots} onChange={e=>setRemoteRoots(e.target.value)} placeholder="留空仅使用远端默认接收位置"/><small>额外目录与替换文件还须在被控端明确授权。</small></label>
        <label className="form-field"><span>允许继承的历史传输 ID，每行一个</span><textarea value={transferIds} onChange={e=>setTransferIds(e.target.value)} placeholder="默认不继承。重连续传时填入原 transferId"/><small>仅可查询或恢复所选设备的明确任务；续传仍检查当前目录权限。</small></label>
      </>}
      <button className="button primary" data-testid="mcp-authorize" disabled={!sessionId||!label.trim()||(files&&!sourceRoots.trim())} onClick={()=>void grant()}>授权所选权限 1 小时</button>
    </fieldset>
    {config&&<div role="status"><p>客户端配置已生成（含凭据，请仅交给已授权的本机客户端）：</p><code className="mcp-config-path">{config}</code><p>启动适配器：<code>filemaster-mcp --config &lt;上述配置路径&gt;</code></p><button className="button secondary" onClick={()=>void navigator.clipboard.writeText(config)}>复制配置路径</button></div>}
    <ul>{state.clients.map(client=><li key={client.clientId}><strong>{client.label}</strong> · 到期 {new Date(client.expiresAtMs).toLocaleTimeString()} · {client.toolNames.length} 项权限 <button className="button quiet" aria-label={`撤销 ${client.label}`} onClick={async()=>{try{const result=await command<{remote:{status:string}[]}>("mcp_revoke",{clientId:client.clientId});await refresh();setError(result.remote.some(r=>r.status!=="succeeded")?"本机权限已撤销；远端释放尚未确认，请观察远端输入状态。":"本机权限已撤销，已向远端请求释放；系统按键状态以远端观测为准。");}catch(e){setError(errorMessage(e));}}}>撤销权限并请求释放</button></li>)}</ul>
    <h3>本机作为被控端：额外接收目录</h3>
    <p>选择正在控制本机的设备后授权。默认接收目录以外的路径和文件替换分别授权。</p>
    <label className="form-field"><span>控制端设备</span><select disabled={targetBusy} value={hostId} onChange={e=>setHostId(e.target.value)}><option value="">请选择设备</option>{hosts.map(s=><option key={s.id} value={s.peer_device_id}>{s.peer_name}</option>)}</select></label>
    <label className="form-field"><span>本机目标目录</span><input value={targetPath} onChange={e=>setTargetPath(e.target.value)}/></label>
    <label><input type="checkbox" checked={replace} onChange={e=>setReplace(e.target.checked)}/>允许通过旧文件哈希检查后替换现有文件</label>
    <button className="button secondary" disabled={!desktop||targetBusy||!hostId||!targetPath.trim()} onClick={()=>void editTarget("authorize_remote_target",targetPath)}>授权此目录</button>
    <ul>{Object.entries(targetGrants).map(([path,allow])=><li key={path}>{path} · {allow?"可替换":"禁止替换"}<button disabled={targetBusy} onClick={()=>void editTarget("revoke_remote_target",path)}>撤销目录权限</button></li>)}</ul>
    <h3>输入状态恢复</h3>
    <p>异常退出后输入状态不确定时，先断开所有会话，人工检查并释放本机按键和鼠标，再确认恢复。</p>
    <label><input type="checkbox" checked={recoveryChecked} onChange={e=>setRecoveryChecked(e.target.checked)}/>我已在本机人工检查键鼠状态</label>
    <button className="button secondary" disabled={!desktop||!recoveryChecked||remoteSessions(status).length>0} onClick={async()=>{try{await command("confirm_remote_input_recovery",{confirmed:true});setRecoveryChecked(false);setError("");}catch(e){setError(errorMessage(e));}}}>确认本机输入已恢复</button>
    {error&&<p role="alert">{error}</p>}
  </section>;
}
