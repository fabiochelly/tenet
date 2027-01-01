// Un disque lent pour le banc `distant` : chaque accès à un fichier sous SLOW_ROOT dort
// SLOW_MS ms (35 par défaut) ; ceux du fil SLOW_THREAD (le début de son nom) sont notés dans
// SLOW_LOG avec leur pile (adresses à donner à `addr2line -Cf -e <binaire de test>`).
//
//   gcc -shared -fPIC -O1 -w -o /tmp/lent.so disque_lent.c -ldl
//   SLOW_ROOT=<projet avec config.inc.php et classes/c3.php> SLOW_LOG=/tmp/lent.log \
//     SLOW_THREAD=app::bench::dis LD_PRELOAD=/tmp/lent.so <binaire de test> \
//     app::bench::distant::distant --ignored --exact --nocapture
#define _GNU_SOURCE
#include <dlfcn.h>
#include <execinfo.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/prctl.h>
#include <dirent.h>
#include <unistd.h>
#include <time.h>
#include <pthread.h>
static __thread int in;
static pthread_mutex_t mu=PTHREAD_MUTEX_INITIALIZER;
static void hit(const char*fn,const char*p){
  if(in||!p)return; const char*root=getenv("SLOW_ROOT"); if(!root||strncmp(p,root,strlen(root)))return;
  in=1; char n[17]={0}; prctl(PR_GET_NAME,n);
  const char*want=getenv("SLOW_THREAD");
  if(want&&!strncmp(n,want,strlen(want))){
    void*b[60]; int k=backtrace(b,60); char buf[4096]; int o=snprintf(buf,sizeof buf,"%s %s |",fn,p);
    for(int i=2;i<k&&o<3900;i++){Dl_info d; if(dladdr(b[i],&d)&&d.dli_fbase&&strstr(d.dli_fname,"tenet"))o+=snprintf(buf+o,sizeof buf-o," %lx",(long)((char*)b[i]-(char*)d.dli_fbase-1));}
    buf[o++]='\n'; const char*l=getenv("SLOW_LOG"); int f=(int)syscall(257,-100,l,O_CREAT|O_APPEND|O_WRONLY,0644); if(f>=0){write(f,buf,o);close(f);}
  }
  const char*ms=getenv("SLOW_MS"); struct timespec t={0,(ms?atoi(ms):35)*1000000L}; nanosleep(&t,0); in=0;
}
#define R(name) static __typeof__(name)*r; if(!r)r=dlsym(RTLD_NEXT,#name)
int statx(int d,const char*restrict p,int fl,unsigned m,struct statx*restrict s){R(statx);if(p&&*p)hit("statx",p);return r(d,p,fl,m,s);}
int open64(const char*p,int f,...){va_list a;va_start(a,f);int m=va_arg(a,int);va_end(a);static int(*r)(const char*,int,...);if(!r)r=dlsym(RTLD_NEXT,"open64");hit("open",p);return r(p,f,m);}
int open(const char*p,int f,...){va_list a;va_start(a,f);int m=va_arg(a,int);va_end(a);static int(*r)(const char*,int,...);if(!r)r=dlsym(RTLD_NEXT,"open");hit("open",p);return r(p,f,m);}
DIR*opendir(const char*p){R(opendir);hit("opendir",p);return r(p);}
char*realpath(const char*restrict p,char*restrict o){R(realpath);hit("realpath",p);return r(p,o);}
ssize_t readlink(const char*restrict p,char*restrict b,size_t n){R(readlink);hit("readlink",p);return r(p,b,n);}
int access(const char*p,int m){R(access);hit("access",p);return r(p,m);}
int stat64(const char*restrict p,struct stat64*restrict s){R(stat64);hit("stat",p);return r(p,s);}
int lstat64(const char*restrict p,struct stat64*restrict s){R(lstat64);hit("lstat",p);return r(p,s);}
int rename(const char*a,const char*b){R(rename);hit("rename",b);return r(a,b);}
int mkdir(const char*p,mode_t m){R(mkdir);hit("mkdir",p);return r(p,m);}
int unlink(const char*p){R(unlink);hit("unlink",p);return r(p);}
