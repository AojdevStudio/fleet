"""Extend upstream's linked-environment fixture in a disposable T3 checkout."""
import os, pathlib, sys
root = pathlib.Path(__file__).parent
source = pathlib.Path(sys.argv[1]) / 'apps/server/src/peer/RemoteDelegation.test.ts'
s = source.read_text().replace('"/home/me/app"', 'process.env.FLEET_FIXTURE!').replace('"/srv/app"', 'process.env.FLEET_FIXTURE!')
s = s.replace('getProviders: Effect.succeed([boxClaude])','getProviders: Effect.succeed([boxClaude, {...boxClaude, instanceId, driver, models:[{...boxClaude.models[0]!,slug:modelSelection.model}]}])').replace('Effect.succeed([boxClaude.instanceId])','Effect.succeed([boxClaude.instanceId, instanceId])')
s = s.replace('Layer.provideMerge(PeerForwarding.layer),','''Layer.provideMerge(Layer.effect(PeerForwarding.PeerForwarding, Effect.gen(function* () {
            const real = yield* PeerForwarding.PeerForwarding;
            return PeerForwarding.PeerForwarding.of({...real,call: (scope,tool,id,args) => {
              if (tool.name==="t3_environment_read") return Effect.succeed({environmentId:id, machine:{
                cpuCount:8,cpuUsedPercent:10,memoryAvailableGb:12,diskFreeGb:100,
                pressure:{cpu:"none",io:"none",disk:"none",memory:"none"}
              }} as never);
              if (tool.name==="t3_thread_list") return Effect.succeed({threads:[],nextCursor:null,total:0} as never);
              return real.call(scope,tool,id,args);
            }});
          })).pipe(Layer.provide(PeerForwarding.layer))),''')
s = s.replace('getById: (id) =>','workspaceScanDirectory: Effect.succeed, getById: (id) =>', 1).replace('getProviders: Effect.succeed([boxClaude,', 'refreshWorkspaceSnapshot: () => Effect.succeed([]), getProviders: Effect.succeed([boxClaude,',1)
cases = (root / 'placement.inc').read_text()
if os.getenv("FLEET_HOLDOUT"):
    cases = cases.replace('role: "research"', 'role: "review"').replace('==="environment-east"', '==="environment-west"').replace('Ref.set(first.', 'Ref.set(placeholder.').replace('Ref.set(second.', 'Ref.set(first.').replace('Ref.set(placeholder.', 'Ref.set(second.').replace('Deferred.succeed(first.finished','Deferred.succeed(placeholder.finished').replace('Deferred.succeed(second.finished','Deferred.succeed(first.finished').replace('Deferred.succeed(placeholder.finished','Deferred.succeed(second.finished').replace('toBe("east")','toBe("west")')
source.with_name('FleetProof.test.ts').write_text(s + cases)
